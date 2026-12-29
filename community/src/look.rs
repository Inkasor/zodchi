//! `init`: looks at a project, tries what could check its edits and proposes a profile.

use crate::ask::Refusal;
use crate::command::SEARCH;
use crate::edits::Changed;
use crate::host::{self, Dirs, Isolation};
use crate::init::{self, Check, Kind, Survey};
use crate::lint;
use crate::run::{Outcome, Reply, World};
use serde_json::{json, Value};
use std::collections::{hash_map::RandomState, BTreeSet};
use std::hash::BuildHasher;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use zodchi_disk::{Fault, Root, Sort};
use zodchi_patch::{closed, Digest, RelPath};
use zodchi_profile::Profile;

const PROFILES: &str = ".zodchi/profiles";
/// The one profile that init writes.
const NAME: &str = "project";
/// The most files of a project that are looked at.
const SEEN: usize = 20_000;
/// The most bytes read from one file and from all of them.
const ONE: u64 = 262_144;
const ALL: usize = 16_777_216;
const TIME: u64 = 300_000;
/// A page is opened after every edit; a browser that a sandbox stops hangs without a word.
const PAGE_TIME: u64 = 60_000;
/// The most names walked below the folders of a profile, and bytes of its candidates that are
/// read as a whole.
const NAMES: usize = 1_000_000;
const WEIGHED: u64 = 16_777_216;
/// The most characters shown of the output of a check that did not pass.
const SHOWN: usize = 600;
const SKIPPED: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "obj",
    "bin",
    "vendor",
    "coverage",
    "__pycache__",
    "venv",
];
/// Those of them that never hold sources of the project; init does not mention them.
const FOREIGN: &[&str] = &["node_modules", "__pycache__", "venv"];
/// The most skipped folders that init names.
const TOLD: usize = 20;
/// Files whose texts prove commands, beside the scripts.
const READ: &[&str] = &[
    "json", "toml", "cfg", "txt", "sln", "csproj", "js", "mjs", "cjs",
];
/// Extensions that a profile allows to edit; below its folders only they are candidates.
const EDITED: &str = "js jsx mjs cjs ts tsx mts cts rs py cs java kt kts go c h cpp cc cxx hpp hh \
    hxx php rb bsl os html htm css scss sql sh ps1 vue svelte";
/// What a linter does and what it saves, for a person who does not program.
const LINTER: &str =
    "It looks for slips such as a missing name. Its plugins and configuration can run project code.";
const SAVES: &str = "The junior model corrects such slips at once, so that they reach neither the user nor a paid turn of the lead.";
const DECLINED: &str = "The user does not want the page to be checked in a browser.";

/// Browser choice is never permission to execute a project command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wish {
    pub browser: Option<bool>,
    pub action: Action,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Preview,
    Try(String),
    Write(String),
}

/// How the one trial of a check ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trial {
    Passed,
    /// With the last output.
    Failed(String),
    /// With the reason.
    Unstarted(String),
}

/// How a check runs here: the isolation, the folders and the witness of a sandbox.
pub struct Place<'a> {
    pub isolation: &'a Isolation,
    pub dirs: Dirs<'a>,
    pub witness: (&'a Path, &'a [String]),
    pub cancel: &'a AtomicBool,
}

struct Seen {
    files: Vec<(String, String)>,
    profiles: Vec<String>,
    /// The `src/bin` folders of Cargo packages: sources under a name that builds use.
    bins: Vec<String>,
    /// The first folders passed over for a name of builds, which may still hold sources.
    skipped: Vec<String>,
    cut: bool,
}

impl Seen {
    /// The folders of the profile: the whole project, and by name what it would skip.
    fn folders(&self) -> Vec<&str> {
        let bins = self.bins.iter().map(String::as_str);
        std::iter::once(".").chain(bins).collect()
    }
}

fn refused(fault: &Fault) -> Refusal {
    Refusal::new(&fault.place, &fault.reason, &fault.next)
}

fn ending(path: &str) -> String {
    let end = path.rsplit_once('.').map_or("", |(_, end)| end);
    end.to_ascii_lowercase()
}

fn edited(path: &str) -> bool {
    let ending = ending(path);
    EDITED.split_whitespace().any(|end| end == ending)
}

/// Include common implicit check inputs without reading every source file.
fn evidence(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    READ.contains(&ending(name).as_str())
        || matches!(name, "pytest.ini" | "conftest.py" | "build.rs")
        || name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py"))
}

/// The visible files of the folder; hidden folders and those of builds are not entered.
fn walk(root: &Root) -> Result<Seen, Refusal> {
    let mut seen = Seen {
        files: Vec::new(),
        profiles: profiles(root)?,
        bins: Vec::new(),
        skipped: Vec::new(),
        cut: false,
    };
    let mut packages = BTreeSet::new();
    let mut folders = vec![String::new()];
    let mut bytes = 0_usize;
    while let Some(folder) = folders.pop() {
        let entries = match root.sample(Path::new(&folder), SEEN) {
            Ok(entries) => entries,
            Err(fault) if folder.is_empty() => return Err(refused(&fault)),
            Err(_) => {
                seen.cut = true;
                continue;
            }
        };
        if entries.iter().any(|entry| entry.name == "Cargo.toml") {
            packages.insert(folder.clone());
        }
        // A package is read before its `src`, so it is known by now.
        let package = match folder.as_str() {
            "src" => Some(""),
            folder => folder.strip_suffix("/src"),
        };
        let sources = package.is_some_and(|package| packages.contains(package));
        for entry in entries {
            let Some(name) = entry.name.to_str() else {
                continue;
            };
            let path = match folder.as_str() {
                "" => name.to_owned(),
                folder => format!("{folder}/{name}"),
            };
            match entry.sort {
                Sort::Folder if !name.starts_with('.') && !SKIPPED.contains(&name) => {
                    folders.push(path);
                }
                Sort::Folder if sources && name == "bin" && RelPath::parse(&path).is_ok() => {
                    // A profile takes 64 folders, the project itself among them.
                    if seen.bins.len() < 63 {
                        seen.bins.push(path.clone());
                        folders.push(path);
                    } else {
                        seen.cut = true;
                    }
                }
                Sort::Folder if SKIPPED.contains(&name) && !FOREIGN.contains(&name) => {
                    if seen.skipped.len() < TOLD {
                        seen.skipped.push(path);
                    }
                }
                Sort::File if seen.files.len() >= SEEN => seen.cut = true,
                Sort::File if !closed(&path) => {
                    let mut text = Vec::new();
                    let wanted = evidence(name) || name.starts_with('.');
                    if wanted && bytes >= ALL {
                        seen.cut = true;
                    } else if wanted && root.read(Path::new(&path), ONE, &mut text).is_err() {
                        seen.cut = true;
                        text.clear();
                    }
                    bytes = bytes.saturating_add(text.len());
                    let text = String::from_utf8(text).unwrap_or_default();
                    seen.files.push((path, text));
                }
                _ => {}
            }
        }
    }
    seen.files.sort_unstable();
    seen.bins.sort_unstable();
    seen.skipped.sort_unstable();
    Ok(seen)
}

/// Whether a folder of a profile leads into a folder of this name.
fn entered(name: &str) -> bool {
    let skipped = |skipped: &&str| name.eq_ignore_ascii_case(skipped);
    !name.starts_with('.') && !SKIPPED.iter().any(skipped)
}

/// Whether a profile may name this folder: a hidden one stays closed, one of builds does not.
fn named(folder: &str) -> bool {
    folder == "." || !folder.split('/').any(|part| part.starts_with('.'))
}

/// The path of a file below a folder of a profile.
fn below<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    match folder {
        "." => Some(path),
        folder => path.strip_prefix(folder)?.strip_prefix('/'),
    }
}

/// Whether a folder of a profile gives the file of this name; nothing is looked up. A folder
/// that the profile names is given whatever its name; the names of builds count below it.
pub(crate) fn through(folders: &[String], path: &str) -> bool {
    let given = |folder: &String| {
        let rest = below(folder, path).filter(|_| named(folder));
        rest.is_some_and(|rest| {
            let (above, name) = rest.rsplit_once('/').unwrap_or(("", rest));
            (above.is_empty() || above.split('/').all(entered)) && !name.starts_with('.')
        })
    };
    folders.iter().any(given)
}

/// The folder of builds that alone keeps this file from the folders of a profile.
pub(crate) fn skipped<'a>(folders: &[String], path: &'a str) -> Option<&'a str> {
    if path.split('/').any(|part| part.starts_with('.')) {
        return None;
    }
    // The nearest named folder tells what is still to be named.
    let rest = folders.iter().filter_map(|folder| below(folder, path));
    let rest = rest.min_by_key(|rest| rest.len())?;
    let mut end = path.len().saturating_sub(rest.len());
    let (above, _) = rest.rsplit_once('/')?;
    for part in above.split('/') {
        end = end.saturating_add(part.len());
        if !entered(part) {
            return path.get(..end);
        }
        end = end.saturating_add(1);
    }
    None
}

fn crowded() -> Refusal {
    let reason = "the folders of the profile hold more than 1000000 entries";
    Refusal::new("files", reason, SEARCH)
}

/// The listed files and the editable ones below the folders, each once and in order, found by
/// names and sizes alone, and whether they are larger than 16 MiB together. More entries than
/// the limit are refused, never cut.
pub(crate) fn inventory(
    root: &Root,
    folders: &[String],
    listed: &[&str],
    visible: &dyn Fn(&str) -> bool,
) -> Result<(Vec<String>, bool), Refusal> {
    let listed = listed.iter().copied().filter(|path| visible(path));
    let mut found: BTreeSet<String> = listed.map(str::to_owned).collect();
    let mut bytes = 0_u64;
    for path in &found {
        // A listed file that cannot be pinned is left to its reader, which says why.
        let size = root.pin(Path::new(path)).map_or(0, |pin| pin.stamp().size);
        bytes = bytes.saturating_add(size);
    }
    let starts = folders.iter().filter(|folder| named(folder));
    let starts = starts.map(|folder| match folder.as_str() {
        "." => "",
        folder => folder,
    });
    let mut ahead: Vec<String> = starts.map(str::to_owned).collect();
    let mut walked = BTreeSet::new();
    let mut left = NAMES;
    while let Some(folder) = ahead.pop() {
        if !walked.insert(folder.clone()) {
            continue;
        }
        // One entry more than is left tells that there are too many.
        let entries = match root.sample(Path::new(&folder), left.saturating_add(1)) {
            Ok(entries) => entries,
            Err(fault) if passed(&fault) => continue,
            Err(fault) if fault.kind == zodchi_disk::Kind::Limit => return Err(crowded()),
            Err(fault) => return Err(refused(&fault)),
        };
        left = left.checked_sub(entries.len()).ok_or_else(crowded)?;
        for entry in entries {
            let Some(name) = entry.name.to_str() else {
                continue;
            };
            let path = match folder.as_str() {
                "" => name.to_owned(),
                folder => format!("{folder}/{name}"),
            };
            match entry.sort {
                Sort::Folder if entered(name) => ahead.push(path),
                Sort::File
                    if !name.starts_with('.')
                        && edited(name)
                        && !found.contains(&path)
                        && visible(&path) =>
                {
                    match root.pin(Path::new(&path)) {
                        Ok(pin) => {
                            bytes = bytes.saturating_add(pin.stamp().size);
                            found.insert(path);
                        }
                        Err(fault) if passed(&fault) => {}
                        Err(fault) => return Err(refused(&fault)),
                    }
                }
                _ => {}
            }
        }
    }
    Ok((found.into_iter().collect(), bytes > WEIGHED))
}

/// A link is never followed, and what is gone is not there.
fn passed(fault: &Fault) -> bool {
    matches!(
        fault.kind,
        zodchi_disk::Kind::Link | zodchi_disk::Kind::Missing
    )
}

fn profiles(root: &Root) -> Result<Vec<String>, Refusal> {
    let entries = match root.list(Path::new(PROFILES), SEEN) {
        Ok(entries) => entries,
        Err(fault) if fault.kind == zodchi_disk::Kind::Missing => return Ok(Vec::new()),
        Err(fault) => return Err(refused(&fault)),
    };
    let names = entries.iter().filter_map(|entry| entry.name.to_str());
    let names = names.filter_map(|name| name.strip_suffix(".json"));
    let mut names: Vec<String> = names.map(str::to_owned).collect();
    names.sort_unstable();
    Ok(names)
}

/// The command as it runs from the top of the project; none when it only works in its folder.
fn from_top(check: &Check) -> Option<Vec<String>> {
    let folder = check.folder.as_str();
    // A project-controlled path must never turn into an option of the tool.
    if check.definition.starts_with('-') || folder.starts_with('-') {
        return None;
    }
    let mut argv = check.argv.clone();
    if folder.is_empty() {
        return Some(argv);
    }
    let inside = |name: &str| format!("{folder}/{name}");
    match argv.first()?.as_str() {
        "cargo" => argv.extend(["--manifest-path".to_owned(), inside("Cargo.toml")]),
        "npm" => {
            argv.insert(1, "--prefix".to_owned());
            argv.insert(2, folder.to_owned());
        }
        "node" | "dotnet" => {
            let last = argv.pop()?;
            argv.push(inside(&last));
        }
        "pytest" => argv.push(folder.to_owned()),
        "pyright" | "pylint" => *argv.last_mut()? = folder.to_owned(),
        _ => return None,
    }
    Some(argv)
}

fn profile(checks: &[Value], declined: bool) -> Value {
    let mut value = json!({ "version": 1, "name": NAME, "checks": checks });
    if declined {
        set(&mut value, "purpose", json!(DECLINED));
    }
    value
}

fn set(value: &mut Value, key: &str, held: Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert(key.to_owned(), held);
    }
}

/// A document trial observes a live file. It has no edit to apply or roll back.
pub struct TrialWorld;

impl World for TrialWorld {
    fn ask(&mut self, _: &str) -> Result<Reply, String> {
        Err("a document trial cannot ask a model".into())
    }

    fn write(&mut self, _: &[Changed]) -> Result<(), String> {
        Err("a document trial cannot write files".into())
    }

    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        Err("a document trial cannot restore files".into())
    }

    fn check(&mut self, _: &mut Vec<String>) -> Outcome {
        Outcome::Unstarted("a document trial cannot run nested checks".into())
    }

    fn cancelled(&mut self) -> bool {
        false
    }
}

fn rust_document(project: &Path) -> Result<Changed, String> {
    let root = zodchi_disk::open_fleeting(project).map_err(|fault| fault.to_string())?;
    let seen = walk(&root).map_err(|fault| fault.reason)?;
    let files: Vec<_> = seen.files.iter().map(|(p, _)| (p.as_str(), "")).collect();
    let survey = init::survey_with(&files, &|name| name == "rust-analyzer");
    let path = survey
        .found
        .into_iter()
        .find(|item| item.argv == ["rust-analyzer"])
        .map(|item| item.definition)
        .ok_or("no live Rust document to check")?;
    Ok(Changed {
        path,
        old: String::new(),
        new: String::new(),
        changes: Vec::new(),
    })
}

/// Runs one command as the only check of a profile.
pub fn attempt(project: &Path, place: &Place<'_>, check: &Value) -> Trial {
    let mut value = profile(std::slice::from_ref(check), false);
    set(&mut value, "files", json!(["init"]));
    let text = value.to_string();
    let profile = match Profile::parse(&text) {
        Ok(profile) => profile,
        Err(fault) => return Trial::Unstarted(fault.to_string()),
    };
    let (isolation, dirs, cancel) = (place.isolation, place.dirs, place.cancel);
    let ready = host::ready(&profile, project, isolation, dirs, place.witness, cancel);
    if let Err(reason) = ready {
        return Trial::Unstarted(reason);
    }
    let Some(single) = profile.checks().first() else {
        return Trial::Unstarted("missing trial check".into());
    };
    let mut ran = Vec::new();
    let rust = single
        .command
        .argv
        .split_first()
        .is_some_and(|(name, args)| lint::rust_analyzer(name, args));
    let outcome = if rust {
        let document = match rust_document(project) {
            Ok(document) => document,
            Err(reason) => return Trial::Unstarted(reason),
        };
        let edit = host::Edit {
            files: &[document],
            world: &mut TrialWorld,
        };
        host::edited(
            &profile,
            project,
            isolation,
            dirs,
            cancel,
            &mut ran,
            Some(edit),
        )
    } else {
        host::checks(&profile, project, isolation, dirs, cancel, &mut ran)
    };
    match outcome {
        Outcome::Passed if ran.contains(&single.name) => Trial::Passed,
        Outcome::Passed => Trial::Unstarted(format!("check {} did not run", single.name)),
        Outcome::Failed { output, .. } => Trial::Failed(output),
        Outcome::Unstarted(reason) => Trial::Unstarted(reason),
    }
}

fn last(text: &str) -> String {
    let skipped = text.chars().count().saturating_sub(SHOWN);
    text.chars().skip(skipped).collect()
}

/// The smallest module, one without a comma first: the trial of an analyzer looks only at
/// it, so that a large project does not take minutes.
fn smallest<'a>(root: &Root, files: &[&'a str]) -> Option<&'a str> {
    let modules = files.iter().copied().filter(|path| lint::module(path));
    let sized = modules.filter_map(|path| {
        let size = root.pin(Path::new(path)).ok()?.stamp().size;
        Some((path.contains(','), size, path))
    });
    sized.min().map(|(_, _, path)| path)
}

/// The command of a trial: an analyzer gets the one module, which the profile never keeps.
fn trial_of(command: &Value, check: &Check, small: Option<&str>) -> Value {
    let mut copy = command.clone();
    let judged = check
        .argv
        .split_first()
        .is_some_and(|(program, arguments)| lint::judged(program, arguments));
    let scope = small.filter(|_| judged);
    if let Some(scope) = scope.and_then(|module| lint::narrowed([module])) {
        let mut argv = check.argv.clone();
        argv.extend(scope);
        set(&mut copy, "argv", json!(argv));
    }
    copy
}

/// A single description drives the preview, trial and saved command. In
/// particular, a subproject's real argv can differ from its short label.
struct Candidate<'a> {
    check: &'a Check,
    command: Option<Value>,
    trial: Option<Value>,
    scripts: Option<String>,
}

/// A package command can launch helpers that the general survey does not
/// read. Bind the exact command's manifest and helpers, not unrelated scripts.
fn script_id(root: &Root, argv: &[String]) -> Result<Option<String>, Refusal> {
    let mut packages = crate::scripts::Packages::default();
    packages.add(root, argv)?;
    let sources = packages.read(root)?.sources;
    Ok(
        (!sources.is_empty())
            .then(|| Digest::of(json!(sources).to_string().as_bytes()).to_string()),
    )
}

fn candidates<'a>(
    root: &Root,
    survey: &'a Survey,
    browser: Option<bool>,
    small: Option<&str>,
) -> Result<Vec<Candidate<'a>>, Refusal> {
    survey
        .found
        .iter()
        .enumerate()
        .map(|(number, check)| {
            let page = check.kind == Kind::Browser;
            let time = if page { PAGE_TIME } else { TIME };
            let name = format!("{}-{number}", check.kind.word());
            let argv = from_top(check);
            let scripts = script_id(root, argv.as_deref().unwrap_or_default())?;
            let command = argv.map(|argv| json!({"name":name,"argv":argv,"timeoutMs":time}));
            let trial = command
                .as_ref()
                .filter(|_| !page || browser == Some(true))
                .map(|value| trial_of(value, check, small));
            Ok(Candidate {
                check,
                command,
                trial,
                scripts,
            })
        })
        .collect()
}

fn stale() -> Refusal {
    Refusal::new(
        "consent",
        "the confirmation is invalid or the checks, project, browser choice or isolation changed",
        "run init again and ask for fresh consent",
    )
}

/// A command line is not enough: the same `npm run test` may now invoke a
/// different script or hook. Bind the review to the bounded discovery inputs.
fn plan(
    root: &Root,
    isolation: &Isolation,
    browser: Option<bool>,
    pages: bool,
    seen: &Seen,
    list: &[Candidate<'_>],
) -> Result<String, Refusal> {
    let commands: Vec<_> = list
        .iter()
        .map(|item| json!([item.check.source, item.command, item.trial, item.scripts]))
        .collect();
    let inputs: Vec<_> = seen
        .files
        .iter()
        .filter(|(path, _)| evidence(path))
        .map(|(path, text)| (path, Digest::of(text.as_bytes()).to_string()))
        .collect();
    let project = crate::consent::identity(root, isolation)?;
    let review = json!([
        "init",
        project,
        browser,
        pages,
        seen.cut,
        seen.folders(),
        inputs,
        commands
    ]);
    Ok(Digest::of(review.to_string().as_bytes()).to_string())
}

/// Recheck the definition before each start, not just before the first one:
/// even a successful build can rewrite a later command in the same manifest.
fn unchanged(root: &Root, seen: &Seen, item: &Check) -> Result<(), Refusal> {
    let path = &item.definition;
    if item.argv == ["rust-analyzer"] {
        let current = rust_document(root.path()).map_err(|_| stale())?;
        if current.path != *path {
            return Err(stale());
        }
    }
    if !evidence(path) {
        return Ok(());
    }
    let original = seen
        .files
        .binary_search_by(|(name, _)| name.cmp(path))
        .ok()
        .and_then(|index| seen.files.get(index))
        .ok_or_else(stale)?;
    let mut now = Vec::new();
    root.read(Path::new(path), ONE, &mut now)
        .map_err(|fault| refused(&fault))?;
    if now != original.1.as_bytes() {
        return Err(stale());
    }
    Ok(())
}

/// A stateless receipt binds the exact passing subset to this review. It is
/// a change detector, not proof of the identity of the person consenting.
fn receipt(plan: &str, mask: &str) -> String {
    let digest = Digest::of(format!("write:{plan}:{mask}").as_bytes());
    format!("{digest}.{mask}")
}

#[derive(Default)]
struct Results {
    told: Vec<Value>,
    good: Vec<Value>,
    mask: String,
    opened: bool,
}

fn reviewed(
    root: &Root,
    seen: &Seen,
    plan: &str,
    list: &[Candidate<'_>],
    action: &Action,
    trial: &mut dyn FnMut(&Value) -> Trial,
) -> Result<Results, Refusal> {
    let selected = match action {
        Action::Try(id) if id != plan => return Err(stale()),
        Action::Write(id) => {
            let (_, mask) = id.split_once('.').ok_or_else(stale)?;
            if mask.len() != list.len()
                || !mask.bytes().all(|c| matches!(c, b'0' | b'1'))
                || receipt(plan, mask) != *id
            {
                return Err(stale());
            }
            Some(mask.as_bytes())
        }
        _ => None,
    };
    let mut results = Results::default();
    for (number, item) in list.iter().enumerate() {
        let check = item.check;
        let page = check.kind == Kind::Browser;
        let runnable = item.trial.as_ref().filter(|_| !page || !results.opened);
        let saved = selected.and_then(|bits| bits.get(number)) == Some(&b'1');
        let (ended, output) = match (action, runnable) {
            (Action::Try(_), Some(command)) => {
                unchanged(root, seen, check)?;
                if item.scripts.is_some() {
                    let argv = from_top(check).ok_or_else(stale)?;
                    if script_id(root, &argv)? != item.scripts {
                        return Err(stale());
                    }
                }
                match trial(command) {
                    Trial::Passed => ("passed", String::new()),
                    Trial::Failed(output) => ("failed", output),
                    Trial::Unstarted(reason) => ("not started", reason),
                }
            }
            (Action::Write(_), Some(_)) if saved => ("saved", String::new()),
            _ if saved => return Err(stale()),
            (Action::Write(_), _) => ("not saved", String::new()),
            _ if item.command.is_none() => (
                "not tried",
                "cannot run safely from the project root".to_owned(),
            ),
            _ => ("not tried", String::new()),
        };
        let passed = matches!(ended, "passed" | "saved");
        results.opened |= page && passed;
        results.mask.push(if passed { '1' } else { '0' });
        if passed {
            results.good.extend(item.command.clone());
        }
        results.told.push(json!({
            "says": check.says,
            "command": check.name,
            "folder": check.folder,
            "source": check.source,
            "check": item.command,
            "try_argv": item.trial.as_ref().and_then(|cmd| cmd.get("argv")),
            "trial": ended,
            "output": last(&output),
        }));
    }
    Ok(results)
}

/// Preview never executes a command. Try never writes the profile. Write
/// verifies a passing selection and never silently runs discovery trials again.
pub fn init(
    project: &Path,
    wish: Wish,
    isolation: &Isolation,
    trial: &mut dyn FnMut(&Value) -> Trial,
    installed: &dyn Fn(&str) -> bool,
) -> Result<Value, Refusal> {
    let root = zodchi_disk::open(project).map_err(|fault| refused(&fault))?;
    init_at(&root, wish, isolation, trial, installed, None)
}

pub(crate) fn init_at(
    root: &Root,
    wish: Wish,
    isolation: &Isolation,
    trial: &mut dyn FnMut(&Value) -> Trial,
    installed: &dyn Fn(&str) -> bool,
    data: Option<&Path>,
) -> Result<Value, Refusal> {
    let seen = walk(root)?;
    if seen.files.is_empty() {
        let next = "run init in the folder of the project, or name it with --project";
        return Err(Refusal::new(
            "project",
            "the folder has no visible file",
            next,
        ));
    }
    let pairs: Vec<(&str, &str)> = seen
        .files
        .iter()
        .map(|(path, text)| (&**path, &**text))
        .collect();
    let survey = init::survey_with(&pairs, installed);
    let files: Vec<&str> = pairs
        .iter()
        .map(|file| file.0)
        .filter(|path| edited(path))
        .collect();
    let writing = matches!(wish.action, Action::Write(_));
    if writing {
        writable(&seen, files.is_empty())?;
    }
    let small = smallest(root, &files);
    let list = candidates(root, &survey, wish.browser, small)?;
    let pages = survey.found.iter().any(|check| check.kind == Kind::Browser)
        || survey.languages.iter().any(|l| l.0 == "HTML");
    let plan = plan(root, isolation, wish.browser, pages, &seen, &list)?;
    let results = reviewed(root, &seen, &plan, &list, &wish.action, trial)?;
    let preview = wish.action == Action::Preview;
    let can_try = list.iter().any(|item| item.trial.is_some());
    let shut = pages
        && wish.browser == Some(true)
        && !writing
        && !results.opened
        && (!preview || !can_try);
    let approval = if writing {
        Some(write(
            root,
            &results.good,
            &seen.folders(),
            pages && wish.browser == Some(false),
            isolation,
        )?)
    } else {
        None
    };
    let broken: Vec<Value> = survey
        .broken
        .iter()
        .map(|one| json!({ "path": one.path, "reason": one.reason }))
        .collect();
    let languages: Vec<Value> = survey
        .languages
        .iter()
        .map(|(name, count)| json!({ "name": name, "files": count }))
        .collect();
    let offered: Vec<Value> = survey
        .linters
        .iter()
        .map(|linter| {
            json!({
                "tool": linter.name,
                "what": LINTER,
                "saves": SAVES,
                "on_this_computer": installed(linter.name),
                "how": linter.install,
            })
        })
        .collect();
    let save = receipt(&plan, &results.mask);
    let advice = if shut {
        SHUT.to_owned()
    } else if writing {
        "Tell the user what is now checked, from the saved entries, and what remains unchecked."
            .to_owned()
    } else if preview && pages && wish.browser.is_none() {
        "Ask whether edits should also be checked in a browser. On yes run init --browser, on no run init --no-browser. Neither runs checks.".to_owned()
    } else if preview && can_try {
        let risk = if *isolation == Isolation::None {
            "without a sandbox, with the user's rights"
        } else {
            "in the sandbox"
        };
        format!("Show the user the project, exact non-null try_argv lists and sources. These commands can run arbitrary project code and hooks {risk}. Ask for explicit consent to try them in this trusted project. Only on yes repeat this command with --try {plan}.")
    } else if !results.good.is_empty() && seen.profiles.is_empty() && !files.is_empty() {
        format!("Explain what passed and failed. Show the exact passed check commands. Ask whether to save and authorize them locally for future edits in this project. Only on yes replace --try and its ID with --write {save}.")
    } else if !seen.profiles.is_empty() {
        "An existing profile is never replaced. Tell the user what was found.".to_owned()
    } else {
        "Tell the user what is missing or failed. Save nothing.".to_owned()
    };
    let advice = if preview && !offered.is_empty() {
        format!("{OFFER} {advice}")
    } else {
        advice
    };
    let mut answer = json!({
        "next": advice,
        "project": root.path().to_string_lossy(),
        "ok": true,
        "state": if writing { "written" } else { "unchanged" },
        "languages": languages,
        "found": results.told,
        "missing": survey.missing,
        "offer": offered,
        "broken": broken,
        "profiles": seen.profiles,
        "editable_files": files.len(),
        "folders": seen.folders(),
        "skipped_folders": seen.skipped,
        "cut": seen.cut,
    });
    if let (Some(approval), Some(data)) = (approval, data) {
        match approval.remember(data) {
            Ok(()) => set(&mut answer, "authorized", true.into()),
            Err(fault) => {
                set(&mut answer, "authorized", false.into());
                set(&mut answer, "warning", fault.reason.into());
                set(&mut answer, "next", json!("The profile was saved, but its approval could not be recorded. Tell the user and review it again before editing."));
            }
        }
    }
    if preview && can_try {
        set(&mut answer, "plan", plan.into());
    } else if !preview && !writing && !results.good.is_empty() {
        set(&mut answer, "receipt", save.into());
    }
    if writing && answer.get("authorized") != Some(&Value::Bool(false)) {
        suggest_instruction(root, &mut answer);
    }
    if let (true, Some(answer)) = (shut, answer.as_object_mut()) {
        answer.insert("page".to_owned(), PAGE.into());
    }
    Ok(answer)
}

/// The line that makes the assistant choose the skill: a description alone does not among many.
const LINE: &str = "For every change of code use the skill `zodchi-community` before you search or read files of the project.";
/// Said after the profile is saved while that line is missing.
const LEAD: &str = "Then recommend to add the text of instruction to the one of its files that you read at the start: without this line you may overlook Zodchi Community and do the work at the full price. Add it only on a yes.";

/// Offer the same optional reminder for newly saved and existing reviewed
/// profiles. Consent to checks is not consent to edit assistant instructions.
pub(crate) fn suggest_instruction(root: &Root, answer: &mut Value) {
    let files = unled(root);
    if files.is_empty() {
        return;
    }
    if let Some(next) = answer.get("next").and_then(Value::as_str) {
        let advice = format!("{next} {LEAD}");
        set(answer, "next", advice.into());
        set(
            answer,
            "instruction",
            json!({ "files": files, "text": LINE }),
        );
    }
}

/// The instructions of the assistants in the top folder that do not lead to the skill yet.
fn unled(root: &Root) -> Vec<&'static str> {
    let text = |name: &str| {
        let mut bytes = Vec::new();
        root.read(Path::new(name), ONE, &mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let holds = |text: &Option<String>, part: &str| {
        let text = text.as_deref().unwrap_or_default();
        text.contains(part)
    };
    let (agents, claude) = (text("AGENTS.md"), text("CLAUDE.md"));
    let mut files = Vec::new();
    if !holds(&agents, "zodchi-community") {
        files.push("AGENTS.md");
    }
    if !holds(&claude, "zodchi-community") && !holds(&claude, "@AGENTS.md") {
        files.push("CLAUDE.md");
    }
    files
}

/// How the lead sets up the check of a page. Measured: Chrome and Edge of the computer do not
/// start inside the sandbox of Codex; the browser of Playwright without a window does on Windows,
/// and on macOS as a single process.
const PAGE: &str = "Chrome and Edge of this computer do not start inside the sandbox, so use the own invisible browser of Playwright: npm install --save-dev playwright-core, npx playwright-core install --only-shell chromium. Then write check-page.mjs in the top folder: import chromium from playwright-core; launch it without channel, without a window and with args ['--single-process'], which macOS needs in the sandbox; open the page as the project serves it, from a server that the script starts on a free port of 127.0.0.1 and stops at the end; do the main actions of the page and compare what it shows; end with an error on a wrong result or on any pageerror; finish within 30 seconds. A script that is there already and failed only needs the same browser and argument.";
const SHUT: &str = "Nothing opens the page yet. Tell the user that the check of the page needs an invisible browser of its own that takes about 330 MB, and ask for consent. On yes do what page says and run init --browser again, on no run init --no-browser.";

/// Said before the rest when a tool is offered.
const OFFER: &str = "First offer each tool of offer apart: say in simple words what it is and what it saves, and whether it is already on this computer. Set up only what the user agrees to and run init again; on a no go on without it.";

/// Whether a profile may be written, asked before anything runs.
fn writable(seen: &Seen, nothing: bool) -> Result<(), Refusal> {
    if !seen.profiles.is_empty() {
        let next = "tell the user; change the existing profile by hand if they want";
        return Err(Refusal::new(
            PROFILES,
            "the project has a profile already",
            next,
        ));
    }
    if nothing {
        let next = "name the folder of the code with --project, or write a profile by hand";
        return Err(Refusal::new("project", "no file could be edited", next));
    }
    Ok(())
}

fn write<'a>(
    root: &'a Root,
    checks: &[Value],
    folders: &[&str],
    declined: bool,
    isolation: &Isolation,
) -> Result<crate::consent::Review<'a>, Refusal> {
    if checks.is_empty() {
        let next = "tell the user what failed; nothing was written";
        return Err(Refusal::new("checks", "no check passed its trial", next));
    }
    // The whole project, so that its size does not matter and new files need no new profile.
    let mut value = profile(checks, declined);
    set(&mut value, "folders", json!(folders));
    let text = format!("{value:#}\n");
    let place = format!("{PROFILES}/{NAME}.json");
    let profile = crate::project::readable(&text)
        .map_err(|reason| Refusal::new(&place, &reason, "write the profile by hand"))?;
    let digest = Digest::of(text.as_bytes());
    let approval = crate::consent::prepare(root, isolation, [(&profile, &digest)])?;
    crate::world::open_folder(&root.path().join(PROFILES)).map_err(|fault| refused(&fault))?;
    if !profiles(root)?.is_empty() {
        return Err(stale());
    }
    let spare = format!(
        "{PROFILES}/.new-{:016x}",
        RandomState::new().hash_one(&place)
    );
    let staged = root.temporary(Path::new(&spare), text.as_bytes(), 0o644);
    staged
        .and_then(|file| file.move_new(Path::new(&place)))
        .map_err(|fault| refused(&fault))?;
    Ok(approval)
}
