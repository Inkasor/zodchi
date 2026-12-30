//! Checks of a profile: in the sandbox of the host or of Codex, directly when neither is there.

use crate::defaults::{Baseline, Snapshot};
use crate::edits::Changed;
use crate::guard::sandboxed;
use crate::lint::{self, Fault};
use crate::run::{Outcome, World};
use std::collections::hash_map::RandomState;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zodchi_disk::{Kind, Root, Sort};
use zodchi_patch::RelPath;
use zodchi_proc::{End, Limits, Program};
use zodchi_profile::{Check, Profile};

/// Bytes kept of each stream; the retained tail alone holds all reported characters.
/// The output of an analyzer has its own limit, `lint::KEPT`.
const KEPT: usize = 65_536;
/// Characters of a failed check that are reported, counted from the end.
const REPORTED: usize = 4_000;
const SECRETS: [&str; 5] = ["TOKEN", "SECRET", "PASSWORD", "API_KEY", "CREDENTIAL"];
const CANCELLED: &str = "The checks were cancelled, so nothing is proven.";
/// Time given to the witness to prove the sandbox of the client.
const WITNESS: Duration = Duration::from_secs(30);

/// Who keeps a check inside a sandbox, if anyone does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// This program already runs inside a sandbox.
    Host,
    /// The Codex program that opens a sandbox for every check.
    Client(PathBuf),
    /// No sandbox: a check runs directly, with the rights of the user.
    None,
}

/// The folders that the checks use.
#[derive(Clone, Copy)]
pub struct Dirs<'a> {
    /// The folder of the locks, where Community also keeps its own files.
    pub locks: &'a Root,
    /// The PATH folders.
    pub programs: &'a [PathBuf],
}

/// What an attempt to write into the home folder showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    Written,
    Denied,
    Faulty(String),
}

/// Chooses the isolation by writing into the home folder of the user; `names` are
/// the names of the environment variables.
pub fn isolation(
    home: &Path,
    client: Option<PathBuf>,
    names: impl IntoIterator<Item = OsString>,
) -> Result<Isolation, String> {
    decide(probe(home), client, names)
}

/// The variable names of this process; the private data folder that Windows gives to a
/// program inside the sandbox of Codex counts as one more name, because Codex sets none there.
pub fn marks(variables: &[(OsString, OsString)]) -> Vec<OsString> {
    let mut names: Vec<OsString> = variables.iter().map(|(name, _)| name.clone()).collect();
    let inside = variables.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("LOCALAPPDATA")
            && value.to_string_lossy().contains(r"\Packages\sandbox.{")
    });
    if cfg!(windows) && inside {
        names.push("WINDOWS_SANDBOX".into());
    }
    names
}

/// Creates and removes one small file with a unique name in `home`.
pub fn probe(home: &Path) -> Probe {
    let refused = |fault: zodchi_disk::Fault| match fault.kind {
        Kind::Denied => Probe::Denied,
        _ => Probe::Faulty(fault.to_string()),
    };
    let name = format!(".zodchi-probe-{:016x}", RandomState::new().hash_one(home));
    let root = match zodchi_disk::open_fleeting(home) {
        Ok(root) => root,
        Err(fault) => return refused(fault),
    };
    let file = match root.temporary(Path::new(&name), b"probe", 0o600) {
        Ok(file) => file,
        Err(fault) => return refused(fault),
    };
    match file.cleanup() {
        Ok(()) => Probe::Written,
        Err(fault) => Probe::Faulty(fault.to_string()),
    }
}

/// A denied write proves a sandbox only together with a variable whose name contains
/// SANDBOX; everything else takes the client when it is found and no sandbox when it is
/// not. A probe that failed for another reason is refused.
pub fn decide(
    probe: Probe,
    client: Option<PathBuf>,
    names: impl IntoIterator<Item = OsString>,
) -> Result<Isolation, String> {
    let marked = names
        .into_iter()
        .any(|name| name.to_string_lossy().contains("SANDBOX"));
    match probe {
        Probe::Denied if marked => Ok(Isolation::Host),
        Probe::Denied | Probe::Written => Ok(client.map_or(Isolation::None, Isolation::Client)),
        Probe::Faulty(fault) => Err(format!(
            "Cannot tell whether a sandbox is active: {fault}. Check the home folder."
        )),
    }
}

/// Finds the program of a check outside the project, before anything of the project runs.
pub fn program(name: &str, project: &Path, folders: &[PathBuf]) -> Result<PathBuf, String> {
    locate(name, project, folders).map_err(Readiness::reason)
}

/// Only a failed search for a check program warrants installation advice.
/// In particular the sandbox witness can print arbitrary text.
pub(crate) enum Readiness {
    MissingTool(String),
    Other(String),
}

impl Readiness {
    fn reason(self) -> String {
        match self {
            Self::MissingTool(reason) | Self::Other(reason) => reason,
        }
    }
}

fn locate(name: &str, project: &Path, folders: &[PathBuf]) -> Result<PathBuf, Readiness> {
    let root = zodchi_disk::resolve(project).map_err(|error| {
        Readiness::Other(format!("the project folder cannot be resolved: {error}"))
    })?;
    let path = Path::new(name);
    if path.is_absolute() {
        return outside(path, &root).ok_or_else(|| {
            Readiness::Other(format!("{name} is not a program file outside the project"))
        });
    }
    if name.is_empty() || name.contains(['/', '\\']) || (cfg!(windows) && name.contains(':')) {
        return Err(Readiness::Other(format!(
            "{name:?} is not a plain program name"
        )));
    }
    let endings: &[&str] = if cfg!(windows) && path.extension().is_none() {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    folders
        .iter()
        .filter(|folder| folder.is_absolute())
        .flat_map(|folder| {
            endings
                .iter()
                .map(move |ending| folder.join(format!("{name}{ending}")))
        })
        .find_map(|found| outside(&found, &root))
        .ok_or_else(|| {
            Readiness::MissingTool(format!("{name} was not found in PATH outside the project"))
        })
}

/// The folder and the real file must lie outside the real project. The found name is
/// kept for the start: some launchers choose what to do by the name of their link.
fn outside(found: &Path, root: &Path) -> Option<PathBuf> {
    let folder = zodchi_disk::resolve(found.parent()?).ok()?;
    let real = zodchi_disk::resolve(found).ok()?;
    let clear = !folder.starts_with(root) && !real.starts_with(root);
    let file = matches!(zodchi_disk::sort(&real), Ok(Sort::File));
    (clear && file).then(|| found.to_path_buf())
}

/// The program to start and its arguments under this isolation.
pub fn line(
    isolation: &Isolation,
    program: &Path,
    arguments: &[String],
) -> Result<(PathBuf, Vec<String>), String> {
    match isolation {
        Isolation::Host | Isolation::None => Ok((program.to_path_buf(), arguments.to_vec())),
        Isolation::Client(client) => {
            let program = program
                .to_str()
                .ok_or_else(|| format!("{} is not UTF-8", program.display()))?;
            Ok((client.clone(), sandboxed(cfg!(windows), program, arguments)))
        }
    }
}

/// The names of the variables that a check must not inherit.
pub fn secrets(names: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    names
        .into_iter()
        .filter(|name| {
            let name = name.to_string_lossy().to_uppercase();
            SECRETS.iter().any(|mark| name.contains(mark))
        })
        .collect()
}

/// One check that is ready to start.
struct Launch<'a> {
    check: &'a Check,
    files: Vec<&'a Changed>,
    path: PathBuf,
    arguments: Vec<String>,
    /// An analyzer whose verdict is read from its output.
    judged: bool,
    /// The approved Rust document server, before sandbox wrapping.
    rust_analyzer: bool,
    /// An analyzer for which the edit changed no module: not run and not counted.
    idle: bool,
}

enum Stage<'a> {
    Preflight,
    Run(Option<&'a [Changed]>),
}

fn matches_path(check: &Check, path: &RelPath) -> bool {
    check.paths.is_empty()
        || check.paths.iter().any(|scope| {
            path.key()
                .strip_prefix(scope.key())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
}

/// Every applicable check once, in profile order with needs first.
fn prepare<'a>(
    profile: &'a Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    stage: Stage<'a>,
) -> Result<Vec<Launch<'a>>, Readiness> {
    let mut distinct = Vec::new();
    let mut seen = BTreeSet::new();
    if let Stage::Run(Some(files)) = stage {
        for file in files {
            let path = RelPath::parse(&file.path).map_err(|error| {
                Readiness::Other(format!(
                    "invalid changed path {:?}: {}",
                    file.path, error.reason
                ))
            })?;
            if seen.insert(path.key().to_owned()) {
                distinct.push((path, file));
            }
        }
    }
    let applies = |check: &Check| {
        matches!(stage, Stage::Preflight)
            || check.paths.is_empty()
            || distinct.iter().any(|(path, _)| matches_path(check, path))
    };
    let mut ready: Vec<Launch<'a>> = Vec::new();
    for wanted in profile.checks() {
        if !wanted.paths.is_empty() {
            if wanted.compare_defaults {
                return Err(Readiness::Other(format!(
                    "check {}: scoped defaults have no known pre-edit scope",
                    wanted.name
                )));
            }
            if matches!(stage, Stage::Run(None)) {
                return Err(Readiness::Other(format!(
                    "check {} requires changed files for its approved paths",
                    wanted.name
                )));
            }
        }
        if !applies(wanted) {
            continue;
        }
        for check in profile.with_needs(&wanted.name) {
            if !applies(check) {
                return Err(Readiness::Other(format!(
                    "check {} needs {} outside its approved paths",
                    wanted.name, check.name
                )));
            }
            if ready.iter().any(|known| known.check.name == check.name) {
                continue;
            }
            let title = &check.name;
            let Some((name, arguments)) = check.command.argv.split_first() else {
                return Err(Readiness::Other(format!(
                    "check {title} has no command. Correct the profile."
                )));
            };
            let other = |reason: String| Readiness::Other(format!("check {title}: {reason}"));
            let found = lint::application(name, arguments)
                .and_then(|name| program(name, project, dirs.programs).ok())
                .map_or_else(|| locate(name, project, dirs.programs), Ok)
                .map_err(|failure| match failure {
                    Readiness::MissingTool(reason) => Readiness::MissingTool(format!(
                        "check {title}: {reason}. Install {name} or add its folder to PATH."
                    )),
                    Readiness::Other(reason) => other(reason),
                })?;
            // The command of the profile is judged, before any sandbox wraps it.
            let judged = lint::judged(name, arguments);
            let rust_analyzer = lint::rust_analyzer(name, arguments);
            if (judged || rust_analyzer) && check.compare_defaults {
                return Err(other("an analyzer cannot also observe defaults".to_owned()));
            }
            let files: Vec<_> = distinct
                .iter()
                .filter(|(path, _)| matches_path(check, path))
                .map(|(_, file)| *file)
                .collect();
            let mut expanded = Vec::new();
            for argument in arguments {
                if argument != "{changed}" {
                    expanded.push(argument.clone());
                    continue;
                }
                if check.paths.is_empty() || check.compare_defaults {
                    return Err(other(
                        "{changed} requires approved paths and an edit".to_owned(),
                    ));
                }
                if cfg!(windows)
                    && found.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat")
                    })
                {
                    return Err(other(
                        "{changed} cannot be passed through a batch shell".to_owned(),
                    ));
                }
                for file in &files {
                    if file.path.starts_with('@') {
                        return Err(other(format!(
                            "unsafe response-file argument: {}",
                            file.path
                        )));
                    }
                    expanded.push(file.path.clone());
                }
            }
            let mut arguments = expanded;
            let mut idle = false;
            if judged && matches!(stage, Stage::Run(Some(_))) {
                match lint::narrowed(files.iter().map(|file| file.path.as_str())) {
                    Some(scope) if scope.is_empty() && !check.paths.is_empty() => {
                        return Err(other(
                            "cannot narrow the analyzer to approved paths".to_owned(),
                        ));
                    }
                    Some(scope) => arguments.extend(scope),
                    None => idle = true,
                }
            }
            // An analyzer that starts gets its configuration before any sandbox wraps it.
            if judged && !idle {
                lint::configure(project, dirs.locks, &mut arguments).map_err(other)?;
            }
            let (path, arguments) = line(isolation, &found, &arguments).map_err(other)?;
            ready.push(Launch {
                check,
                files,
                path,
                arguments,
                judged,
                rust_analyzer,
                idle,
            });
        }
    }
    if ready.is_empty() {
        return Err(Readiness::Other(
            "no check applies to the changed files".to_owned(),
        ));
    }
    Ok(ready)
}

/// Proves before any paid call that every check can start and that the sandbox of the
/// client works. Nothing of the project is started.
pub fn ready(
    profile: &Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    witness: (&Path, &[String]),
    cancel: &AtomicBool,
) -> Result<(), String> {
    preflight(profile, project, isolation, dirs, witness, cancel)
        .map(|_| ())
        .map_err(Readiness::reason)
}

/// The exact launches proved ready, not commands taken from check output.
pub(crate) struct Plan<'a>(Vec<Launch<'a>>);

pub(crate) fn preflight<'a>(
    profile: &'a Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    witness: (&Path, &[String]),
    cancel: &AtomicBool,
) -> Result<Plan<'a>, Readiness> {
    let ready = prepare(profile, project, isolation, dirs, Stage::Preflight)?;
    prove(project, isolation, witness, cancel).map_err(Readiness::Other)?;
    Ok(Plan(ready))
}

const INVALID: &str = "invalid or incomplete defaults observation";

impl Plan<'_> {
    /// Only independently approved comparison commands run before an edit. Never run
    /// prerequisites implicitly or substitute their results for the checks after it.
    pub(crate) fn baseline(self, project: &Path, cancel: &AtomicBool) -> Result<Baseline, String> {
        let mut before = Baseline::new();
        if !self.0.iter().any(|launch| launch.check.compare_defaults) {
            return Ok(before);
        }
        let removed = secrets(std::env::vars_os().map(|(name, _)| name));
        let removed: Vec<&OsStr> = removed.iter().map(OsString::as_os_str).collect();
        for launch in self.0.iter().filter(|launch| launch.check.compare_defaults) {
            if cancel.load(Ordering::Acquire) {
                return Err(CANCELLED.to_owned());
            }
            let name = &launch.check.name;
            let report = start(launch, project, &removed, cancel)?;
            match report.end {
                End::Code(0) => {
                    let snapshot = Snapshot::read(&report.stdout, KEPT)
                        .ok_or_else(|| format!("check {name}: {INVALID}"))?;
                    before.insert(name.clone(), snapshot);
                }
                End::Cancelled => return Err(CANCELLED.to_owned()),
                end => return Err(format!("check {name} failed before the edit: {end:?}")),
            }
        }
        Ok(before)
    }
}

fn prove(
    project: &Path,
    isolation: &Isolation,
    witness: (&Path, &[String]),
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !matches!(isolation, Isolation::Client(_)) {
        return Ok(());
    }
    let (witness, arguments) = witness;
    if !witness.is_absolute() {
        return Err(format!(
            "The sandbox witness {} is not an absolute program. Give its full path.",
            witness.display()
        ));
    }
    if cancel.load(Ordering::Acquire) {
        return Err(CANCELLED.to_owned());
    }
    let (path, arguments) = line(isolation, witness, arguments)?;
    let arguments: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let removed = secrets(std::env::vars_os().map(|(name, _)| name));
    let removed: Vec<&OsStr> = removed.iter().map(OsString::as_os_str).collect();
    let program = Program {
        path: &path,
        args: &arguments,
        cwd: project,
        remove: &removed,
        set: &[],
    };
    let limits = Limits {
        time: WITNESS,
        stdout: KEPT,
        stderr: KEPT,
        queue: KEPT,
    };
    let report = zodchi_proc::run(program, limits, Vec::new(), cancel).map_err(|fault| {
        format!(
            "sandbox witness: {} {} Install or repair {}.",
            fault.reason(),
            fault.next(),
            path.display()
        )
    })?;
    let isolated = String::from_utf8_lossy(&report.stdout.bytes)
        .lines()
        .any(|line| line == "isolated");
    match report.end {
        End::Code(0) if isolated => Ok(()),
        End::Cancelled => Err(CANCELLED.to_owned()),
        _ => Err(format!(
            "The sandbox is not proven, so no check may start. Repair Codex and try again. Output:\n{}",
            tail(&report.stdout.bytes, &report.stderr.bytes)
        )),
    }
}

/// An edit that is written in the project: its files and the world that can put them back.
pub struct Edit<'a> {
    pub files: &'a [Changed],
    pub world: &'a mut dyn World,
}

/// Runs the checks of the profile and stops at the first one that does not pass.
pub fn checks(
    profile: &Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    cancel: &AtomicBool,
    ran: &mut Vec<String>,
) -> Outcome {
    edited(profile, project, isolation, dirs, cancel, ran, None)
}

/// The checks after an edit: an analyzer looks only at the changed modules, and its faults
/// of a module and code count only when the original text had fewer of them.
pub fn edited(
    profile: &Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    cancel: &AtomicBool,
    ran: &mut Vec<String>,
    edit: Option<Edit<'_>>,
) -> Outcome {
    // Standalone trials of unscoped analyzers treat an irrelevant edit as a no-op.
    // Real::check calls compared directly and requires proof from this invocation.
    let trial = edit.is_some() && profile.checks().iter().all(|check| check.paths.is_empty());
    match compared(profile, project, isolation, dirs, cancel, (ran, None), edit) {
        Outcome::Unstarted(reason) if trial && reason == IDLE => Outcome::Passed,
        outcome => outcome,
    }
}

const IDLE: &str = "no check applies to the changed files: all checks were idle";

pub(crate) fn compared(
    profile: &Profile,
    project: &Path,
    isolation: &Isolation,
    dirs: Dirs<'_>,
    cancel: &AtomicBool,
    (ran, before): (&mut Vec<String>, Option<&Baseline>),
    mut edit: Option<Edit<'_>>,
) -> Outcome {
    let files = edit.as_ref().map(|edit| edit.files);
    let initial = ran.len();
    let ready = match prepare(profile, project, isolation, dirs, Stage::Run(files)) {
        Ok(ready) => ready,
        Err(failure) => return Outcome::Unstarted(failure.reason()),
    };
    let removed = secrets(std::env::vars_os().map(|(name, _)| name));
    let removed: Vec<&OsStr> = removed.iter().map(OsString::as_os_str).collect();
    for launch in &ready {
        if cancel.load(Ordering::Acquire) {
            return Outcome::Unstarted(CANCELLED.to_owned());
        }
        let check = launch.check;
        let name = &check.name;
        if launch.idle {
            continue;
        }
        if let Some(need) = check.needs.iter().find(|need| {
            ready.iter().any(|prior| {
                prior.check.name == **need
                    && !prior.check.paths.is_empty()
                    && !ran.iter().skip(initial).any(|done| done == *need)
            })
        }) {
            return Outcome::Unstarted(format!(
                "check {name} needs {need}, which was idle within its approved paths"
            ));
        }
        if launch.judged || launch.rust_analyzer {
            let found = if launch.rust_analyzer {
                match rust_documents(launch, project, cancel) {
                    Ok(None) => continue,
                    Ok(Some(faults)) => Ok(faults),
                    Err(reason) => Err(format!("check {name}: {reason}")),
                }
            } else {
                let run = || analyze(launch, project, &removed, cancel);
                run().and_then(|faults| match edit.as_mut() {
                    Some(edit) if !faults.is_empty() => witnessed(name, edit, faults, run),
                    _ => Ok(faults),
                })
            };
            match found {
                Ok(faults) if faults.is_empty() => ran.push(name.clone()),
                Ok(faults) => {
                    return Outcome::Failed {
                        name: name.clone(),
                        output: lint::report(&faults),
                        finished: true,
                    }
                }
                Err(reason) => return Outcome::Unstarted(reason),
            }
            continue;
        }
        let original = if check.compare_defaults {
            let Some(snapshot) = before.and_then(|all| all.get(name)) else {
                return Outcome::Unstarted(format!("check {name} needs a baseline"));
            };
            Some(snapshot)
        } else {
            None
        };
        let report = match start(launch, project, &removed, cancel) {
            Ok(report) => report,
            Err(reason) => return Outcome::Unstarted(reason),
        };
        match report.end {
            End::Code(0) => {
                if let Some(original) = original {
                    let result = Snapshot::read(&report.stdout, KEPT)
                        .ok_or_else(|| INVALID.to_owned())
                        .and_then(|after| original.verify(&after));
                    if let Err(output) = result {
                        return Outcome::Failed {
                            name: name.clone(),
                            output: tail(output.as_bytes(), &[]),
                            finished: true,
                        };
                    }
                }
                ran.push(name.clone());
            }
            End::Cancelled => return Outcome::Unstarted(CANCELLED.to_owned()),
            End::Code(_) | End::Signal(_) | End::TimedOut => {
                let mut output = tail(&report.stdout.bytes, &report.stderr.bytes);
                if matches!(report.end, End::TimedOut) {
                    let limit = check.command.timeout_ms;
                    output = format!("The check exceeded its {limit} ms.\n{output}");
                }
                return Outcome::Failed {
                    name: name.clone(),
                    output,
                    finished: !matches!(report.end, End::TimedOut),
                };
            }
        }
    }
    if ran.len() == initial {
        return Outcome::Unstarted(IDLE.to_owned());
    }
    Outcome::Passed
}

/// One shared deadline for all changed Rust documents. None means no session ran.
fn rust_documents(
    launch: &Launch<'_>,
    project: &Path,
    cancel: &AtomicBool,
) -> Result<Option<Vec<Fault>>, String> {
    let started = Instant::now();
    let limit = Duration::from_millis(launch.check.command.timeout_ms);
    let mut documents = launch
        .files
        .iter()
        .filter(|file| Path::new(&file.path).extension() == Some(OsStr::new("rs")))
        .peekable();
    if documents.peek().is_none() {
        return Ok(None);
    }
    let root = zodchi_disk::open_fleeting(project).map_err(|error| error.to_string())?;
    let mut found = None;
    for file in documents {
        let path = file.path.as_str();
        // An empty replacement may also be a live, empty document.
        if file.new.is_empty()
            && matches!(root.pin(Path::new(path)), Err(error) if error.kind == Kind::Missing)
        {
            continue;
        }
        let remaining = limit.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err("Rust diagnostics exceeded the check timeout".to_owned());
        }
        let faults = lint::pull(
            &root,
            &launch.path,
            &launch.arguments,
            path,
            "rust",
            remaining.min(Duration::from_secs(300)),
            cancel,
        )
        .map_err(|reason| format!("{path}: {reason}"))?;
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.to_owned());
        }
        if started.elapsed() >= limit {
            return Err("Rust diagnostics exceeded the check timeout".to_owned());
        }
        found.get_or_insert_with(Vec::new).extend(faults);
    }
    Ok(found)
}

/// Starts one check in the project and waits for its end.
fn start(
    launch: &Launch<'_>,
    project: &Path,
    removed: &[&OsStr],
    cancel: &AtomicBool,
) -> Result<zodchi_proc::Report, String> {
    let arguments: Vec<&OsStr> = launch.arguments.iter().map(OsStr::new).collect();
    let program = Program {
        path: &launch.path,
        args: &arguments,
        cwd: project,
        remove: removed,
        set: &[],
    };
    let limits = Limits {
        time: Duration::from_millis(launch.check.command.timeout_ms),
        stdout: if launch.judged { lint::KEPT } else { KEPT },
        stderr: KEPT,
        queue: KEPT,
    };
    zodchi_proc::run(program, limits, Vec::new(), cancel).map_err(|fault| {
        format!(
            "check {}: {} {} Install or repair {}.",
            launch.check.name,
            fault.reason(),
            fault.next(),
            launch.path.display()
        )
    })
}

/// One run of an analyzer: its counted faults, or why the check did not run.
fn analyze(
    launch: &Launch<'_>,
    project: &Path,
    removed: &[&OsStr],
    cancel: &AtomicBool,
) -> Result<Vec<Fault>, String> {
    let name = &launch.check.name;
    let root = zodchi_disk::resolve(project)
        .map_err(|error| format!("the project folder cannot be resolved: {error}"))?;
    let report = start(launch, project, removed, cancel)?;
    let verdict = match report.end {
        End::Cancelled => return Err(CANCELLED.to_owned()),
        End::TimedOut => Err("it exceeded its time limit"),
        _ if report.stdout.omitted > 0 => Err("its output is larger than 16 MiB"),
        end => lint::faults(
            end == End::Code(0),
            &report.stdout.bytes,
            &root.to_string_lossy(),
            &launch.check.codes,
        ),
    };
    verdict.map_err(|reason| {
        let said = tail(&[], &report.stderr.bytes);
        let text = format!("check {name} did not run: {reason}. Repair bsl-analyzer.\n{said}");
        text.trim_end().to_owned()
    })
}

/// Runs the analyzer once more on the original text and keeps the faults that the edit
/// added. The edit is written again only when it added none.
fn witnessed(
    name: &str,
    edit: &mut Edit<'_>,
    faults: Vec<Fault>,
    run: impl FnOnce() -> Result<Vec<Fault>, String>,
) -> Result<Vec<Fault>, String> {
    edit.world.restore(edit.files).map_err(|reason| {
        format!("check {name}: the faults before the edit cannot be counted: {reason}")
    })?;
    let before = run()?;
    let added = lint::added(faults, &lint::counts(&before));
    if added.is_empty() {
        edit.world.write(edit.files).map_err(|reason| {
            format!("check {name}: the edit cannot be written again: {reason}")
        })?;
    }
    Ok(added)
}

fn tail(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::new();
    let mut warnings = String::new();
    for (stream, bytes) in [("stdout", stdout), ("stderr", stderr)] {
        match std::str::from_utf8(bytes) {
            Ok(valid) => text.push_str(valid),
            Err(error) => {
                // A bounded stream can end in the middle of a UTF-8 character.
                // Keep its verified prefix, without guessing a legacy encoding.
                if error.error_len().is_none() {
                    if let Some(prefix) = bytes.get(..error.valid_up_to()) {
                        if let Ok(valid) = std::str::from_utf8(prefix) {
                            text.push_str(valid);
                        }
                    }
                }
                warnings.push_str(&format!(
                "{stream} is not valid UTF-8. The tool may use a Windows OEM or ANSI code page. \
                 Configure the tool to emit UTF-8 or transcode from its known code page.\n"
            ));
            }
        }
    }
    // Keep the guidance even when the readable stream fills the entire tail.
    if !warnings.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&warnings);
    }
    let last = text.char_indices().rev().nth(REPORTED.saturating_sub(1));
    text.split_off(last.map_or(0, |(at, _)| at))
}

#[test]
fn check_output_utf8() {
    let stdout = "Проверка ???\n";
    let stderr = "Ошибка: файл не найден 🦀\n";
    assert_eq!(
        tail(stdout.as_bytes(), stderr.as_bytes()),
        format!("{stdout}{stderr}")
    );
    let long = "Я".repeat(REPORTED);
    let output = tail(long.as_bytes(), "🦀".as_bytes());
    assert_eq!(output.chars().count(), REPORTED);
    assert_eq!(
        output,
        format!("{}🦀", "Я".repeat(REPORTED.saturating_sub(1)))
    );
}

#[test]
fn check_output_truncated() {
    let mut bytes = "Ошибка: нет файла".as_bytes().to_vec();
    bytes.extend([0xf0, 0x9f]);
    let message = tail(&[], &bytes);
    assert!(message.starts_with(
        "Ошибка: нет файла
"
    ));
    assert!(message.contains("stderr is not valid UTF-8"));
}

#[test]
fn check_output_oem() {
    // Привет in CP866.
    let oem = [0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2];
    let readable = format!("{}Ошибка ???", "Ж".repeat(REPORTED));
    let output = tail(&oem, readable.as_bytes());
    assert_eq!(output.chars().count(), REPORTED);
    assert!(output.contains("Ошибка ???"));
    assert!(output.contains("stdout is not valid UTF-8"));
    assert!(!output.contains("stderr"));
    assert!(output.contains("Windows OEM or ANSI"));
    assert!(output.contains("emit UTF-8"));
    assert!(output.contains("transcode from its known code page"));
    assert!(!output.contains('\u{fffd}'));
}

#[test]
fn check_output_ansi() {
    // Привет in Windows-1251.
    let ansi = [0xcf, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2];
    let output = tail("Готово ???\n".as_bytes(), &ansi);
    assert!(output.starts_with("Готово ???\n"));
    assert!(output.contains("stderr is not valid UTF-8"));
    assert!(!output.contains("stdout"));
    assert!(output.contains("Windows OEM or ANSI"));
    assert!(output.contains("emit UTF-8"));
    assert!(output.contains("transcode from its known code page"));
    assert!(!output.contains('\u{fffd}'));
    let both = tail(&ansi, &ansi);
    assert!(both.contains("stdout is not valid UTF-8"));
    assert!(both.contains("stderr is not valid UTF-8"));
    assert!(both.chars().count() <= REPORTED);
}
