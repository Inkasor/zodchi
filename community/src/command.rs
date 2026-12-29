//! The command of zodchi-community: everything that decides. `main.rs` only hands in the process.

use crate::ask::{self, sized, Prepared, Refusal, Revealed};
use crate::edits::Changed;
use crate::find::{self, Chosen};
use crate::host::{self, Dirs, Isolation, Probe};
use crate::hunks;
use crate::install::{install_with, Client as Host, Places};
use crate::look::{self, Action, Place, Wish};
use crate::model::{self, Choice, Halt, Watch};
use crate::project::{self, Project, Selection};
use crate::run::{self, Calls, Limits, Reply, Report, Route};
use crate::sift;
use crate::split::Picked;
use crate::window::{self, Folders, Window};
use crate::world::{self, Model, Real};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use zodchi_contract::{budget, Client, Failure, Request, Spent};
use zodchi_disk::{Fault, Kind, Root};
use zodchi_profile::Profile;

const HELP: &str = "zodchi-community: one request, one checked edit.
  do \"REQUEST\" [--files src/a.js src/b.js] [--project DIR]
    --files: the files to change first, then the files to read
  patch [--project DIR]  (a *** Begin Patch text on standard input)
  init [--browser | --no-browser] [--try PLAN | --write RECEIPT] [--project DIR]
    preview only; with consent, try the reviewed plan, then save its passing checks without rerunning
  init --trust REVIEW [--project DIR]
    remember consent for existing profiles reviewed after a do or patch refusal
  models
    list client paths, effective routes and built-in choices without starting a client
  models --set ROLE PROVIDER:MODEL[:EFFORT]
    save search, simple, ordinary or strong for this user; ZODCHI_COMMUNITY_MODEL takes priority
  models --reset
    remove all saved model overrides
  install [--yes] [--codex-rules]
    preview; --yes places the program and skills; --codex-rules adds prompt-only rules for do and patch
  demo
    offline: try a rejected edit, rollback and a successful edit without installation
  isolated
A value that begins with a dash goes after \"--\".";
/// The most bytes of a patch on standard input.
const INPUT: u64 = 1_048_576;
/// The most lines of the diff in an answer.
const DIFF: usize = 60;
const FOLDER: &str = "ZodchiCommunity";
const APPLIED: &str =
    "Applied. Only listed checks ran and passed. Compare the diff with the request. If it doesn't fit, rerun the command with corrections. Don't explore, reread files or repeat checks. Run at most one more short command, only if it can settle a real doubt left by the diff. Briefly report what you did, tested and didn't test. If nobody saw the change in the running program, say it wasn't tried there.";
/// After a client that did not start or cannot serve, when nothing was paid.
const BYPASS: &str =
    "do not run do again; do the task through patch and tell the user what the reason names";
/// After a failed call that was paid.
const PAID: &str = "do not run do again; tell the user that the call was paid and ask how to go on";
/// The first fields of every printed answer, in their order.
const FIRST: [&str; 5] = ["next", "ok", "state", "place", "reason"];
/// Said before anything runs and in the answer when no sandbox keeps the checks.
pub const WARNING: &str = "The checks of the profile run without a sandbox, with the rights of the user, so use this only in a project that you trust; installing Codex gives a sandbox.";
/// The header of a file in a patch.
const UPDATE: &str = "*** Update File: ";

pub enum Command {
    Help,
    Demo,
    /// The placing of the program and its skill, with the consent of the user.
    Install {
        yes: bool,
        codex_rules: bool,
    },
    Isolated,
    Models,
    SetModel(String, String),
    ResetModels,
    Init(Wish, PathBuf),
    Trust(String, PathBuf),
    Run(Task),
}

pub enum Mode {
    Do,
    /// The patch on standard input.
    Patch,
}

pub struct Task {
    pub mode: Mode,
    pub request: String,
    /// The files to send; none means all files of the only profile.
    pub files: Vec<String>,
    pub project: PathBuf,
}

/// What `main` reads from its process.
pub struct Process {
    pub variables: Vec<(OsString, OsString)>,
    /// This program, the witness of the sandbox.
    pub program: PathBuf,
    pub temporary: PathBuf,
}

/// Opens one conversation for its first request, hands its client to the body and closes it
/// afterwards; the flag stops the client and its process.
pub type Open<'a> = Box<
    dyn FnMut(&Request, &AtomicBool, &mut dyn FnMut(&mut dyn Client)) -> Result<(), Failure> + 'a,
>;

/// What one run of do or patch works with; made only when the edit is prepared.
pub struct Setup<'a> {
    /// The name of the model that `open` reaches.
    pub name: Option<String>,
    /// Called only by a delegated run: for the edit, and before that for a search.
    pub open: Open<'a>,
    /// The longest silence and the longest total time of the model.
    pub patience: model::Patience,
    pub isolation: Isolation,
    /// The folder of the locks.
    pub folder: Root,
    /// The PATH folders.
    pub folders: Vec<PathBuf>,
    pub witness: (PathBuf, Vec<String>),
    /// Takes the line of warning before the work starts.
    pub warn: Box<dyn FnOnce(&str) + 'a>,
}

impl Process {
    fn get(&self, name: &str) -> Option<&OsStr> {
        let found = self.variables.iter().find(|(key, _)| {
            // Windows does not tell the cases of a variable name apart.
            key == name || cfg!(windows) && key.eq_ignore_ascii_case(name)
        });
        found.map(|(_, value)| value.as_os_str())
    }

    fn folder(&self, name: &str) -> Option<PathBuf> {
        let folder = self.get(name).map(PathBuf::from);
        folder.filter(|folder| folder.is_absolute())
    }

    /// The folders of the programs, last that of the application behind bsl-analyzer.
    pub fn programs(&self) -> Vec<PathBuf> {
        let path = self.get("PATH");
        let path = path.map(|path| std::env::split_paths(path).collect());
        let mut folders: Vec<PathBuf> = path.unwrap_or_default();
        let usual = || self.home().map(|home| home.join(".bsl-analyzer"));
        let analyzer = self.folder("BSL_ANALYZER_HOME").or_else(usual);
        folders.extend(analyzer.map(|folder| folder.join("bin")));
        folders
    }

    /// The mark of Claude Code; other hosts, such as FreeHand, count as it when only its
    /// client is installed.
    fn client(&self) -> Option<&'static str> {
        let inside = self
            .get("CLAUDECODE")
            .is_some_and(|value| !value.is_empty());
        (inside || model::only_claude(&self.programs())).then_some("1")
    }

    fn home(&self) -> Option<PathBuf> {
        self.folder(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
    }
}

const ORIGINAL: &str = "VALUE=350\nLIMIT=3\n";
const CORRECT_VALUE: &str = "VALUE=375\nLIMIT=3\n";
const CONTRACT: &str = "value contract";
const MISMATCH: &str = "VALUE must be 375 with LIMIT=3 unchanged";

struct Demo {
    contents: String,
    checked: String,
    restored: bool,
    accepted: bool,
    model_calls: usize,
}

impl Demo {
    fn edit(&self, value: &str) -> Changed {
        Changed {
            path: "settings.txt".to_owned(),
            old: self.contents.clone(),
            new: self.contents.replace("350", value),
            changes: Vec::new(),
        }
    }

    fn failure(&self, reason: &str) -> (String, u8) {
        let answer = json!({"ok": false, "reason": reason, "model_calls": self.model_calls});
        (printed(&answer), 1)
    }
}

impl run::World for Demo {
    fn ask(&mut self, _: &str) -> Result<Reply, String> {
        self.model_calls = self.model_calls.saturating_add(1);
        Err("the offline demo cannot call a model".to_owned())
    }

    fn write(&mut self, files: &[Changed]) -> Result<(), String> {
        let [file] = files else {
            return Err("expected one demo file".to_owned());
        };
        if file.path != "settings.txt" || self.contents != file.old {
            return Err("the demo file does not match the edit".to_owned());
        }
        self.contents.clone_from(&file.new);
        Ok(())
    }

    fn check(&mut self, ran: &mut Vec<String>) -> run::Outcome {
        self.checked.clone_from(&self.contents);
        if self.contents == CORRECT_VALUE {
            ran.push(CONTRACT.to_owned());
            run::Outcome::Passed
        } else {
            run::Outcome::Failed {
                name: CONTRACT.to_owned(),
                output: MISMATCH.to_owned(),
                finished: true,
            }
        }
    }

    fn restore(&mut self, files: &[Changed]) -> Result<(), String> {
        let [file] = files else {
            return Err("expected one demo file to restore".to_owned());
        };
        if file.path != "settings.txt" || self.contents != file.new {
            return Err("cannot restore an unexpected demo edit".to_owned());
        }
        self.contents.clone_from(&file.old);
        self.restored = true;
        Ok(())
    }

    fn accept(&mut self) -> Result<(), String> {
        if self.contents != self.checked || self.contents != CORRECT_VALUE {
            return Err("cannot accept an unchecked demo value".to_owned());
        }
        self.accepted = true;
        Ok(())
    }

    fn cancelled(&mut self) -> bool {
        false
    }
}

fn demo() -> (String, u8) {
    let mut world = Demo {
        contents: ORIGINAL.to_owned(),
        checked: String::new(),
        restored: false,
        accepted: false,
        model_calls: 0,
    };
    let changed = world.edit("374");
    let first = run::patch(&mut world, vec![changed]);
    if world.checked != "VALUE=374\nLIMIT=3\n"
        || first.failed.as_deref() != Some(CONTRACT)
        || !first
            .failure
            .as_ref()
            .is_some_and(|failure| failure.place == CONTRACT && failure.reason == MISMATCH)
    {
        return world.failure("the value contract did not reject 374");
    }
    if !world.restored || world.accepted || world.contents != ORIGINAL || first.state != "unchanged"
    {
        return world.failure("rollback did not restore the original file");
    }
    if world.model_calls != 0 {
        return world.failure("the offline demo attempted a model call");
    }
    let changed = world.edit("375");
    let second = run::patch(&mut world, vec![changed]);
    if second.failure.is_some()
        || second.state != "changed"
        || second.checks != [CONTRACT]
        || !world.accepted
        || world.checked != CORRECT_VALUE
        || world.contents != CORRECT_VALUE
    {
        return world.failure("375 was not checked and accepted with LIMIT=3 unchanged");
    }
    if world.model_calls != 0 {
        return world.failure("the offline demo attempted a model call");
    }
    let answer = json!({
        "ok": true,
        "rejected": 374,
        "reason": MISMATCH,
        "restored": world.restored,
        "accepted": 375,
        "final": world.contents,
        "model_calls": world.model_calls,
    });
    (printed(&answer), 0)
}

/// The whole command: the text for standard output and the exit code.
pub fn start(
    arguments: &[OsString],
    process: &Process,
    input: &mut dyn Read,
    cancel: &AtomicBool,
) -> (String, u8) {
    match parse(arguments) {
        Err(refusal) => (printed(&refused(&refusal)), 2),
        Ok(Command::Help) => (HELP.to_owned(), 0),
        Ok(Command::Demo) => demo(),
        Ok(command @ (Command::Models | Command::SetModel(_, _) | Command::ResetModels)) => {
            let (answer, code) = ended(models(process, command));
            (printed(&answer), code)
        }
        Ok(Command::Isolated) => {
            let home = process.home();
            if home.is_some_and(|home| host::probe(&home) == Probe::Denied) {
                ("isolated".to_owned(), 0)
            } else {
                ("not isolated".to_owned(), 1)
            }
        }
        Ok(Command::Install { yes, codex_rules }) => {
            let result = places(process).and_then(|places| install_with(&places, yes, codex_rules));
            let (answer, code) = ended(result);
            (printed(&answer), code)
        }
        Ok(Command::Init(wish, project)) => {
            after_recovery(project::scope(&project), process, |root| {
                let setup = runtime(process, None, isolation(process, &root)?)?;
                let preview = matches!(wish.action, Action::Preview);
                let mut answer = look(&root, wish, setup, cancel, &data(process)?)?;
                if preview && answer.get("ok") == Some(&Value::Bool(true)) {
                    set(&mut answer, "models", models(process, Command::Models)?);
                }
                Ok(answer)
            })
        }
        Ok(Command::Trust(id, project)) => after_recovery(
            project::locate(&project).map(|root| (root, None)),
            process,
            |root| {
                let project = project::from_root(root)?;
                let review =
                    crate::consent::review(&project, &isolation(process, project.root())?)?;
                let mut answer = review.approve(&id, &data(process)?)?;
                set(
                    &mut answer,
                    "project",
                    json!(project.root().path().to_string_lossy()),
                );
                look::suggest_instruction(project.root(), &mut answer);
                Ok(answer)
            },
        ),
        Ok(Command::Run(task)) => after_recovery(
            project::locate(&task.project).map(|root| (root, None)),
            process,
            |root| {
                let project = project::from_root(root)?;
                let isolation = isolation(process, project.root())?;
                let review = crate::consent::review(&project, &isolation)?;
                if !review.allowed(&data(process)?)? {
                    return Ok(review.ask());
                }
                serve(&task, &project, process, input, cancel, |junior| {
                    review.recheck(&project, &isolation)?;
                    runtime(process, junior, isolation)
                })
            },
        ),
    }
}

/// Before any trial, profile load, patch input or model request. Report the
/// actual restores even if recovery or the subsequent command fails.
fn after_recovery(
    scope: Result<(Root, Option<Root>), Refusal>,
    process: &Process,
    run: impl FnOnce(Root) -> Result<Value, Refusal>,
) -> (String, u8) {
    let mut back = Vec::new();
    let mut recovered_project = None;
    let recovery = scope.and_then(|(owner, nested)| {
        // Before a nested profile exists, edits from the requested folder
        // belong to its parent. Never redirect setup or its trials there.
        let pending = pending_store(&owner, process)?;
        let child = nested
            .as_ref()
            .map(|root| pending_store(root, process))
            .transpose()?
            .flatten();
        if pending.is_some() && child.is_some() {
            return Err(Refusal::new(
                "recovery",
                "both the parent project and the requested folder have pending edits",
                "inspect both undo records before retrying",
            ));
        }
        if let Some(folder) = pending {
            recovered_project = Some(owner.path().to_path_buf());
            world::recover(&owner, &folder, &mut back)?;
        }
        let Some(target) = nested else {
            return Ok((owner, None));
        };
        // Keep the parent lock through discovery, trials or publication. The
        // target lock is always taken second, including for orphaned records.
        let folder = world::open_folder(&neutral(process)?).map_err(store_fault)?;
        let parent = clean_lock(&owner, &folder)?;
        if let Some(folder) = child {
            recovered_project = Some(target.path().to_path_buf());
            world::recover(&target, &folder, &mut back)?;
        }
        Ok((target, Some(parent)))
    });
    let partial = recovery.is_err() && !back.is_empty();
    let (mut answer, code) = ended(recovery.and_then(|(root, _parent)| run(root)));
    if let Some(project) = recovered_project {
        set(
            &mut answer,
            "recovered_project",
            json!(project.to_string_lossy()),
        );
    }
    if partial {
        set(&mut answer, "state", json!("partly restored"));
    }
    if !back.is_empty() {
        let next = answer
            .get("next")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let next = format!("{BACK} {next}");
        set(&mut answer, "next", next.into());
        set(&mut answer, "recovered", back.into());
    }
    (printed(&answer), code)
}

/// Another run may have stopped between recovery and taking this lock.
/// Never check or delegate from a snapshot that still needs recovery.
fn clean_lock(root: &Root, folder: &Root) -> Result<zodchi_disk::Lock, Refusal> {
    let guard = world::lock(root, folder)?;
    if world::pending(root, folder)? {
        return Err(Refusal::new(
            "recovery",
            "an undo record is pending",
            "inspect the interrupted edit before retrying",
        ));
    }
    Ok(guard)
}

/// Runs init with the isolation of a setup, under the lock of the project.
fn look(
    root: &Root,
    wish: Wish,
    setup: Setup<'_>,
    cancel: &AtomicBool,
    data: &Path,
) -> Result<Value, Refusal> {
    let _guard = clean_lock(root, &setup.folder)?;
    if setup.isolation == Isolation::None && matches!(wish.action, Action::Try(_)) {
        (setup.warn)(WARNING);
    }
    let place = Place {
        isolation: &setup.isolation,
        dirs: Dirs {
            locks: &setup.folder,
            programs: &setup.folders,
        },
        witness: (&setup.witness.0, &setup.witness.1),
        cancel,
    };
    let mut trial = |check: &Value| look::attempt(root.path(), &place, check);
    let installed = |name: &str| host::program(name, root.path(), &setup.folders).is_ok();
    let mut answer = look::init_at(
        root,
        wish,
        &setup.isolation,
        &mut trial,
        &installed,
        Some(data),
    )?;
    let kept = match setup.isolation {
        Isolation::None => "none",
        _ => "sandbox",
    };
    set(&mut answer, "isolation", json!(kept));
    Ok(answer)
}

/// The answer as the program prints it: what the lead acts on comes before the rest.
pub fn printed(answer: &Value) -> String {
    let Some(object) = answer.as_object() else {
        return answer.to_string();
    };
    let first = FIRST
        .iter()
        .filter_map(|&key| Some((key, object.get(key)?)));
    let rest = object.iter().map(|(key, value)| (key.as_str(), value));
    let rest = rest.filter(|(key, _)| !FIRST.contains(key));
    let fields: Vec<String> = first
        .chain(rest)
        .map(|(key, value)| format!("{}:{value}", Value::from(key)))
        .collect();
    format!("{{{}}}", fields.join(","))
}

pub fn parse(arguments: &[OsString]) -> Result<Command, Refusal> {
    let mut rest = arguments.iter().peekable();
    let Some(first) = rest.next() else {
        return Ok(Command::Help);
    };
    let name = utf8(first)?;
    match name.as_str() {
        "--help" => return Ok(Command::Help),
        "demo" if rest.next().is_none() => return Ok(Command::Demo),
        "demo" => return Err(wrong("demo takes no arguments")),
        "models" => {
            return match arguments {
                [_] => Ok(Command::Models),
                [_, flag] if flag == "--reset" => Ok(Command::ResetModels),
                [_, flag, role, value] if flag == "--set" => {
                    let (role, value) = (utf8(role)?, utf8(value)?);
                    if !model::roles().any(|known| known == role) {
                        return Err(wrong(
                            "model role must be search, simple, ordinary or strong",
                        ));
                    }
                    model::parse_choice(&value).map_err(|reason| wrong(&reason))?;
                    Ok(Command::SetModel(role, value))
                }
                _ => Err(wrong(
                    "use models, models --set ROLE PROVIDER:MODEL[:EFFORT] or models --reset",
                )),
            };
        }
        "init" => return wished(rest),
        "install" => {
            let (mut yes, mut codex_rules) = (false, false);
            for flag in rest {
                match flag.to_str() {
                    Some("--yes") if !yes => yes = true,
                    Some("--codex-rules") if !codex_rules => codex_rules = true,
                    Some("--help") => return Ok(Command::Help),
                    _ => return Err(wrong("install takes --yes and --codex-rules once each")),
                }
            }
            return Ok(Command::Install { yes, codex_rules });
        }
        "do" | "patch" | "isolated" => {}
        _ => return Err(wrong("unknown command")),
    }
    let (mut values, mut files, mut project) = (Vec::new(), Vec::new(), PathBuf::from("."));
    let mut literal = false;
    let mut before = None;
    while let Some(argument) = rest.next() {
        let flag = argument.to_str();
        match flag.filter(|flag| !literal && flag.starts_with('-')) {
            None => values.push(utf8(argument)?),
            Some("--") => literal = true,
            Some("--help") => return Ok(Command::Help),
            Some("--files") if name == "patch" => return Err(wrong("patch takes no --files")),
            Some(flag @ ("--files" | "--project")) => {
                let value = rest.next().filter(|value| {
                    let another = value.to_str().is_some_and(|text| text.starts_with("--"));
                    !value.is_empty() && !another
                });
                let value = value.ok_or_else(|| wrong(&format!("{flag} needs a value")))?;
                if flag == "--project" {
                    project = PathBuf::from(value);
                } else {
                    // At the first --files: how many arguments stood before the list.
                    before = before.or(Some(values.len()));
                    files.push(names(value)?);
                    while let Some(value) = rest.next_if(|value| !option(value)) {
                        files.push(names(value)?);
                    }
                }
            }
            Some(_) => return Err(wrong("unknown flag")),
        }
    }
    if name == "isolated" {
        return match arguments.len() {
            1 => Ok(Command::Isolated),
            _ => Err(wrong("isolated takes no arguments")),
        };
    }
    if name == "patch" {
        if !values.is_empty() {
            return Err(wrong("patch takes only --project"));
        }
        return Ok(Command::Run(Task {
            mode: Mode::Patch,
            request: String::new(),
            files,
            project,
        }));
    }
    let request = only(values, before)?;
    Ok(Command::Run(Task {
        mode: Mode::Do,
        request,
        files,
        project,
    }))
}

fn wished<'a>(mut rest: impl Iterator<Item = &'a OsString>) -> Result<Command, Refusal> {
    let (mut wish, mut project) = (Wish::default(), None);
    let mut trust = None;
    while let Some(argument) = rest.next() {
        match argument.to_str() {
            Some("--help") => return Ok(Command::Help),
            Some(flag @ ("--try" | "--write" | "--trust"))
                if wish.action == Action::Preview && trust.is_none() =>
            {
                let value = rest
                    .next()
                    .filter(|value| !value.is_empty() && !option(value))
                    .ok_or_else(|| wrong("confirmation needs the ID from the reviewed answer"))?;
                let id = utf8(value)?;
                match flag {
                    "--try" => wish.action = Action::Try(id),
                    "--write" => wish.action = Action::Write(id),
                    _ => trust = Some(id),
                }
            }
            Some(flag @ ("--browser" | "--no-browser")) if wish.browser.is_none() => {
                wish.browser = Some(flag == "--browser");
            }
            Some("--project") if project.is_none() => {
                let value = rest
                    .next()
                    .filter(|value| !value.is_empty() && !option(value));
                project = Some(PathBuf::from(
                    value.ok_or_else(|| wrong("--project needs a value"))?,
                ));
            }
            _ => {
                return Err(wrong(
                    "init takes only its flags, --browser or --no-browser once",
                ))
            }
        }
    }
    let project = project.unwrap_or_else(|| PathBuf::from("."));
    match trust {
        Some(_) if wish.browser.is_some() => Err(wrong("--trust takes only --project")),
        Some(id) => Ok(Command::Trust(id, project)),
        None => Ok(Command::Init(wish, project)),
    }
}

/// The path as a profile writes it: with forward slashes and without a leading `./`.
/// Only an exact path of a profile is ever read, so an unsafe one is refused by name.
fn normalized(path: &str) -> String {
    let path = path.replace('\\', "/");
    path.trim_start_matches("./").to_owned()
}

fn wrong(reason: &str) -> Refusal {
    Refusal::new("command line", reason, "see zodchi-community --help")
}

/// Whether an argument ends the list of --files.
fn option(value: &OsString) -> bool {
    value.to_str().is_some_and(|text| text.starts_with('-'))
}

/// Keep each argument together until the project root is known.
fn names(value: &OsString) -> Result<String, Refusal> {
    let value = utf8(value)?;
    let value = normalized(value.trim());
    if value.is_empty()
        || value
            .split_whitespace()
            .any(|part| normalized(part).is_empty())
    {
        return Err(wrong("--files needs a value"));
    }
    Ok(value)
}

/// The one REQUEST of do; with --files it stands before the first of them.
fn only(mut values: Vec<String>, before: Option<usize>) -> Result<String, Refusal> {
    if before == Some(0) {
        let next = "do \"REQUEST\" --files src/a.js src/b.js";
        return Err(Refusal::new(
            "command line",
            "no REQUEST before --files",
            next,
        ));
    }
    if values.len() > 1 {
        let next = "put the whole request in one pair of quotes";
        return Err(Refusal::new(
            "command line",
            "exactly one REQUEST is needed",
            next,
        ));
    }
    match values.pop() {
        Some(request) if !request.trim().is_empty() => Ok(request),
        Some(_) => Err(wrong("the request is empty")),
        None => Err(wrong("exactly one REQUEST is needed")),
    }
}

fn utf8(value: &OsString) -> Result<String, Refusal> {
    let text = value.to_str().map(str::to_owned);
    text.ok_or_else(|| wrong("an argument is not UTF-8"))
}

/// `execute_in` for a process without variables: the default model and its built-in window.
pub fn execute<'a>(
    task: &Task,
    input: &mut dyn Read,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(bool) -> Result<Setup<'a>, Refusal>,
) -> (Value, u8) {
    let process = Process {
        variables: Vec::new(),
        program: PathBuf::new(),
        temporary: PathBuf::new(),
    };
    execute_in(task, &process, input, cancel, setup)
}

/// Lower-level embedding API for callers that have already approved the project.
/// Use `start` for CLI recovery and local profile consent. `setup` is told
/// whether a model is needed and is called at most once.
/// The variables of `process` name the model and the settings of the user.
pub fn execute_in<'a>(
    task: &Task,
    process: &Process,
    input: &mut dyn Read,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(bool) -> Result<Setup<'a>, Refusal>,
) -> (Value, u8) {
    ended(project::locate(&task.project).and_then(|root| {
        serve(
            task,
            &project::from_root(root)?,
            process,
            input,
            cancel,
            |junior| setup(junior.is_some()),
        )
    }))
}

fn ended(result: Result<Value, Refusal>) -> (Value, u8) {
    match result {
        Ok(answer) => {
            let code = u8::from(answer.get("ok") != Some(&Value::Bool(true)));
            (answer, code)
        }
        Err(refusal) => (unasked(&refusal, None), 1),
    }
}

/// What a delegated run has chosen before its setup: the model and its window.
struct Junior {
    choice: Choice,
    window: Window,
    /// Why this model took the place of the default one.
    reason: Option<&'static str>,
    /// The lead named no file and the request is above the measure: the files must be searched
    /// for.
    search: bool,
}

/// The most tokens against which the first request of a default model is measured, also with
/// the files that the program added after a search.
const SMALL: usize = 100_000;

/// The next step of such a request.
pub(crate) const SEARCH: &str = "find with one search which files the change needs, without opening them, then run do again with --files, the files to change first";

const MODELS: &str = "models.json";
const MODEL_LIMIT: u64 = 65_536;

fn model_error(reason: &str) -> Refusal {
    Refusal::new(
        "model",
        reason,
        "Check ZODCHI_COMMUNITY_MODEL and models.json permissions and syntax, or run zodchi-community models --reset to clear saved overrides.",
    )
}

fn model_fault(fault: Fault) -> Refusal {
    model_error(&format!("{MODELS}: {fault}"))
}

fn model_folder(process: &Process) -> Result<Option<Root>, Refusal> {
    match zodchi_disk::open(&data(process)?) {
        Ok(folder) => Ok(Some(folder)),
        Err(fault) if fault.kind == Kind::Missing => Ok(None),
        Err(fault) => Err(model_fault(fault)),
    }
}

fn saved_models(folder: Option<&Root>) -> Result<model::Settings, Refusal> {
    let Some(folder) = folder else {
        return Ok(model::Settings::new());
    };
    let mut bytes = Vec::new();
    match folder.read(Path::new(MODELS), MODEL_LIMIT, &mut bytes) {
        Ok(_) => {}
        Err(fault) if fault.kind == Kind::Missing => return Ok(model::Settings::new()),
        Err(fault) => return Err(model_fault(fault)),
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| model_error("models.json is not UTF-8"))?;
    model::settings(text).map_err(|reason| model_error(&format!("{MODELS}: {reason}")))
}

fn selected_model(
    process: &Process,
    saved: &model::Settings,
    role: &str,
) -> Result<(Choice, &'static str), Refusal> {
    let wanted = process
        .get(model::VARIABLE)
        .map(|value| {
            value
                .to_str()
                .ok_or_else(|| model_error("ZODCHI_COMMUNITY_MODEL is not UTF-8"))
        })
        .transpose()?;
    model::route(role, wanted, saved, process.client()).map_err(|reason| model_error(&reason))
}

fn run_model(process: &Process, role: &str) -> Result<(Choice, &'static str), Refusal> {
    // The variable-free embedding API has no user directory.
    let folder = if process.program.as_os_str().is_empty() && data(process).is_err() {
        None
    } else {
        model_folder(process)?
    };
    selected_model(process, &saved_models(folder.as_ref())?, role)
}

fn model_report(process: &Process, saved: &model::Settings) -> Result<Value, Refusal> {
    let mut routes = json!({});
    for role in model::roles() {
        let (choice, source) = selected_model(process, saved, role)?;
        set(
            &mut routes,
            role,
            json!({
                "provider": choice.provider, "model": choice.model,
                "effort": choice.effort, "source": source
            }),
        );
    }
    let folders = process.programs();
    let codex = model::codex_path(&folders).ok();
    let claude = zodchi_provider_claude::find(None, &folders, cfg!(windows)).ok();
    let mut suggestions = Vec::new();
    if codex.is_none() {
        suggestions.push("Install Codex and add codex to PATH to use Codex models.");
    }
    if claude.is_none() {
        suggestions.push("Install Claude Code and add claude to PATH to use Claude models.");
    }
    if process.get(model::VARIABLE).is_some() {
        suggestions.push("Unset ZODCHI_COMMUNITY_MODEL to use per-role settings.");
    }
    suggestions.push("Run the selected client separately to check sign-in. Use zodchi-community models --set ROLE PROVIDER:MODEL[:EFFORT] or models --reset.");
    Ok(json!({
        "ok": true, "clients": {
            "codex": codex.as_ref().map(|path| path.to_string_lossy()),
            "claude": claude.as_ref().map(|path| path.to_string_lossy())
        },
        "routes": routes, "choices": model::built_ins(), "suggestions": suggestions
    }))
}

fn models(process: &Process, command: Command) -> Result<Value, Refusal> {
    let folder = match command {
        Command::SetModel(_, _) => Some(world::open_folder(&data(process)?).map_err(model_fault)?),
        _ => model_folder(process)?,
    };
    if matches!(command, Command::Models) || folder.is_none() {
        return model_report(process, &saved_models(folder.as_ref())?);
    }
    let folder = folder.ok_or_else(|| model_error("Missing user data folder"))?;
    let _lock = folder.lock(Path::new("models.lock")).map_err(model_fault)?;
    let path = Path::new(MODELS);
    let previous = match folder.pin(path) {
        Ok(pin) => Some(pin),
        Err(fault) if fault.kind == Kind::Missing => None,
        Err(fault) => return Err(model_fault(fault)),
    };
    if let Command::SetModel(role, value) = command {
        let mut saved = saved_models(Some(&folder))?;
        saved.insert(role, value);
        let report = model_report(process, &saved)?;
        let bytes = serde_json::to_vec(&saved).map_err(|error| model_error(&error.to_string()))?;
        if bytes.len() as u64 > MODEL_LIMIT {
            return Err(model_error("models.json would exceed 65536 bytes"));
        }
        let name = format!("models-{}.tmp", std::process::id());
        let staged = folder
            .temporary(Path::new(&name), &bytes, 0o600)
            .map_err(model_fault)?;
        match previous {
            Some(pin) => staged.replace(pin),
            None => staged.move_new(path),
        }
        .map_err(model_fault)?;
        Ok(report)
    } else {
        let report = model_report(process, &model::Settings::new())?;
        if let Some(pin) = previous {
            folder.remove(pin).map_err(model_fault)?;
        }
        Ok(report)
    }
}

/// The model for the sent files and the window that the settings of the user leave it.
fn choose(
    process: &Process,
    project: &Root,
    prepared: &Prepared,
    named: bool,
) -> Result<Junior, Refusal> {
    let paths: Vec<&str> = prepared
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let (choice, source) = run_model(process, model::edit_role(&paths))?;
    let junior = resolved(process, project, choice, None);
    // Only the default simple model takes the step, and only before the first question.
    let wider = model::wider(&junior.choice).filter(|_| source == "default");
    if named && wider.is_none() {
        return Ok(junior);
    }
    // This measure only chooses the way: a request that fits keeps the window of the model.
    let measure = match junior.window.tokens {
        tokens if source == "default" && tokens > SMALL => SMALL,
        tokens => tokens,
    };
    let first = model::request(&junior.choice, &prepared.text, measure)
        .map_err(|reason| Refusal::new("model", &reason, "check the model"))?;
    if model::estimate(&first) <= budget(measure) {
        return Ok(junior);
    }
    Ok(match wider {
        Some((wider, why)) if named => resolved(process, project, wider, Some(why)),
        _ => Junior {
            search: true,
            ..junior
        },
    })
}

/// The model with the window that the settings of the user leave it.
fn resolved(
    process: &Process,
    project: &Root,
    choice: Choice,
    reason: Option<&'static str>,
) -> Junior {
    let home = process.home();
    let claude = process.folder("CLAUDE_CONFIG_DIR");
    let codex = process.folder("CODEX_HOME");
    let folders = Folders {
        home: home.as_deref(),
        claude: claude.as_deref(),
        codex: codex.as_deref(),
    };
    let window: Window = window::resolve(choice.provider, &choice.model, project, folders);
    Junior {
        choice,
        window,
        reason,
        search: false,
    }
}

fn serve<'a>(
    task: &Task,
    project: &Project,
    process: &Process,
    input: &mut dyn Read,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    if matches!(task.mode, Mode::Patch) {
        return patched(project, input, cancel, setup);
    }
    let mut files = Vec::new();
    for value in &task.files {
        if value.contains(char::is_whitespace) && project.legacy_list(value) {
            files.extend(value.split_whitespace().map(normalized));
        } else {
            files.push(value.clone());
        }
    }
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let (profile, selection) = project.select(&task.request, &paths)?;
    let mut reading: Vec<&str> = Vec::new();
    let result = match &selection {
        Selection::Whole(prepared) => {
            let read = prepared.files.iter().filter(|file| file.read_only);
            reading.extend(read.map(|file| file.path.as_str()));
            delegated(project, profile, prepared, task, process, cancel, setup)
        }
        Selection::Large(found) => {
            let found: Vec<&str> = found.iter().map(String::as_str).collect();
            let wide = Wide {
                project,
                request: &task.request,
                paths: &found,
                process,
            };
            by_words(profile, &wide, cancel, setup)
        }
    };
    // The lead learns what was only read, also when nothing was done.
    let mut answer = result.unwrap_or_else(|refusal| unasked(&refusal, Some(profile)));
    set(&mut answer, "profile", json!(profile.name()));
    set(&mut answer, "read_only", json!(reading));
    Ok(answer)
}

/// Chooses the model, measures the request, sets up and only then asks.
fn delegated<'a>(
    project: &Project,
    profile: &Profile,
    prepared: &Prepared,
    task: &Task,
    process: &Process,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    let root = project.root();
    let junior = choose(process, root, prepared, !task.files.is_empty())?;
    if junior.search {
        let search = Search {
            project,
            request: &task.request,
            all: prepared,
            process,
        };
        return match preflight(root, &search) {
            // The headers alone exceed the outline: the files are first sifted by words.
            Err(refusal) if refusal.place == "outline" => {
                let paths = prepared.files.iter().map(|file| file.path.as_str());
                let paths: Vec<&str> = paths.collect();
                let wide = Wide {
                    project,
                    request: &task.request,
                    paths: &paths,
                    process,
                };
                by_words(profile, &wide, cancel, setup)
            }
            asked => searched(root, profile, &search, asked?, cancel, setup),
        };
    }
    if let Some(least) = least(prepared)? {
        let search = Search {
            project,
            request: &task.request,
            all: prepared,
            process,
        };
        return by_routines(profile, &search, &least, cancel, setup);
    }
    let first = opening(prepared, &junior)?;
    let setup = setup(Some(&junior))?;
    let mut answer = worked(root, profile, setup, cancel, |ground, open| {
        converse(ground, open, prepared, &junior, &first)
    })?;
    if let Some(reason) = junior.reason {
        set(&mut answer, "model_reason", json!(reason));
    }
    Ok(answer)
}

/// The first request of an edit, once it fits its model.
fn opening(prepared: &Prepared, junior: &Junior) -> Result<Request, Refusal> {
    let (choice, window) = (&junior.choice, &junior.window);
    sized(&prepared.text, &prepared.files, choice, window)?;
    model::request(choice, &prepared.text, window.tokens)
        .map_err(|reason| Refusal::new("model", &reason, "check the model"))
}

/// The least that an edit of these files is shown when large modules are among them: no
/// routine yet. It is measured before the routines are known.
fn least(prepared: &Prepared) -> Result<Option<Prepared>, Refusal> {
    let large = ask::large_modules(prepared);
    if large.is_empty() {
        return Ok(None);
    }
    let none = vec![Picked::default(); large.len()];
    ask::parted(prepared, &large, &none, None).map(Some)
}

/// The edit of files that need no search but have large modules.
fn by_routines<'a>(
    profile: &Profile,
    search: &Search<'_>,
    least: &Prepared,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    let root = search.project.root();
    let junior = choose(search.process, root, least, true)?;
    let first = opening(least, &junior)?;
    // The question is proven to fit before anything is opened.
    asking(root, search, search.all)?;
    let setup = setup(Some(&junior))?;
    let mut crafted = None;
    let mut answer = worked(root, profile, setup, cancel, |ground, mut open| {
        if ground.cancel.load(Ordering::SeqCst) {
            return never_asked().0;
        }
        model::watched(ground.patience, ground.cancel, |watch| {
            watch.carry();
            let (report, made) = edited(
                watch,
                ground,
                &mut open,
                search,
                search.all,
                (junior, first),
                &[],
            );
            crafted = Some(made);
            report
        })
    })?;
    if let Some(made) = crafted {
        made.told(&mut answer);
    }
    Ok(answer)
}

/// The edit of a run: its model, once it is asked, and the routines that it was shown.
#[derive(Default)]
struct Edited {
    junior: Option<Junior>,
    routines: Vec<Revealed>,
}

impl Edited {
    fn told(self, answer: &mut Value) {
        if let Some(edit) = self.junior {
            set(answer, "model", json!(label(&edit.choice)));
            if let Some(reason) = edit.reason {
                set(answer, "model_reason", json!(reason));
            }
        }
        if !self.routines.is_empty() {
            let one = |one: Revealed| json!({ "file": one.file, "names": one.names });
            let routines: Vec<Value> = self.routines.into_iter().map(one).collect();
            set(answer, "routines", json!(routines));
        }
    }
}

/// The question about the routines of the large modules of `files` and its model.
fn asking(
    root: &Root,
    search: &Search<'_>,
    files: &Prepared,
) -> Result<(Junior, Request), Refusal> {
    let large = ask::large_modules(files);
    ask::routines_question(files, &large)?;
    let junior = searcher(root, search.process)?;
    let tokens = junior.window.tokens;
    let question = model::routines_request(&junior.choice, search.request, &large, tokens);
    let question = fitting(question, &junior)?;
    Ok((junior, question))
}

/// Edits the selected files in a conversation of its own. For large modules the routines are
/// asked first, and the edit is shown them with their links. `before` are the paid calls of
/// this run that came before.
fn edited(
    watch: &Watch<'_>,
    ground: &Ground<'_>,
    open: &mut Open<'_>,
    search: &Search<'_>,
    selected: &Prepared,
    (junior, first): (Junior, Request),
    before: &[&Reply],
) -> (Report, Edited) {
    let mut asked = before.to_vec();
    if ask::large_modules(selected).is_empty() {
        let report = conversation(watch, ground, open, selected, &junior, &first);
        let made = Edited {
            junior: Some(junior),
            routines: Vec::new(),
        };
        return (summed(report, &asked), made);
    }
    let mut calls = Calls::default();
    asked.iter().for_each(|reply| calls.add(Some(reply)));
    let mut spent = Some(calls);
    let failed = |spent, refusal| (unedited(spent, refusal), Edited::default());
    let (asker, question) = match asking(ground.root, search, selected) {
        Ok(asking) => asking,
        Err(refusal) => return failed(spent, refusal),
    };
    let reply = match consulted(watch, open, asker.choice.provider, &question, &mut spent) {
        Ok(reply) => reply,
        Err(report) => return (*report, Edited::default()),
    };
    // The other files are read within the same total time.
    watch.begin();
    let shown = linked(ground, search, selected, &reply.text);
    let ready = shown.and_then(|shown| {
        let junior = choose(search.process, ground.root, &shown, true)?;
        let first = opening(&shown, &junior)?;
        Ok((shown, junior, first))
    });
    let (shown, junior, first) = match ready {
        Ok(ready) => ready,
        Err(refusal) => return failed(spent, refusal),
    };
    watch.begin();
    if let Some(refusal) = interrupted(watch) {
        return failed(spent, refusal);
    }
    let report = conversation(watch, ground, open, &shown, &junior, &first);
    asked.push(&reply);
    let made = Edited {
        junior: Some(junior),
        routines: shown.routines,
    };
    (summed(report, &asked), made)
}

/// The selected files with the routines that the answer names and the calls of them.
fn linked(
    ground: &Ground<'_>,
    search: &Search<'_>,
    selected: &Prepared,
    answer: &str,
) -> Result<Prepared, Refusal> {
    let large = ask::large_modules(selected);
    let chosen = find::routines_chosen(answer, &large)?;
    let names: Vec<Vec<&str>> = large
        .iter()
        .zip(&chosen)
        .map(|(module, chosen)| {
            let own = chosen.change.iter();
            let own = own.filter_map(|&at| module.routines.get(at));
            own.map(|routine| routine.name.as_str()).collect()
        })
        .collect();
    let modules: Vec<(&str, &[&str])> = large
        .iter()
        .zip(&names)
        .map(|(module, names)| (module.path, names.as_slice()))
        .collect();
    let calls = search.project.calls(ground.profile, &modules)?;
    ask::parted(selected, &large, &chosen, Some(&calls))
}

/// The report with the calls that came before the edit; an unknown payment of the edit keeps
/// the sum unknown.
fn summed(mut report: Report, before: &[&Reply]) -> Report {
    if let Some(calls) = &mut report.spent {
        before.iter().for_each(|reply| calls.add(Some(reply)));
    }
    report
}

/// What a search and the choice among its files work with.
struct Search<'a> {
    project: &'a Project,
    request: &'a str,
    /// All visible files, with the texts that the outline shows and the edit changes.
    all: &'a Prepared,
    process: &'a Process,
}

/// What the search by words works with: the paths of all candidates, not their texts.
struct Wide<'a> {
    project: &'a Project,
    request: &'a str,
    paths: &'a [&'a str],
    process: &'a Process,
}

/// The files of a search and, when they were edited, the model of the edit.
struct Found {
    chosen: Chosen,
    /// The words by which the files were sifted first; none without that step.
    words: Vec<String>,
    edit: Edited,
}

/// Searches for the files and edits only those, in one setup and under one lock.
fn searched<'a>(
    root: &Root,
    profile: &Profile,
    search: &Search<'_>,
    (junior, question): (Junior, Request),
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    let setup = setup(Some(&junior))?;
    let mut found = None;
    let answer = worked(root, profile, setup, cancel, |ground, open| {
        let (report, picked) = sought(ground, open, search, &junior, &question);
        found = picked;
        report
    })?;
    Ok(reported(answer, &junior, found))
}

/// `searched` in a project too large for one outline: the model of the search first names
/// words, and only the files that hold them are searched.
fn by_words<'a>(
    profile: &Profile,
    wide: &Wide<'_>,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    let root = wide.project.root();
    let junior = searcher(root, wide.process)?;
    ask::words_question(wide.request, wide.paths).map_err(advised)?;
    let (choice, tokens) = (&junior.choice, junior.window.tokens);
    let question = model::words_request(choice, wide.request, wide.paths, tokens);
    let question = fitting(question, &junior)?;
    let setup = setup(Some(&junior))?;
    let mut found = None;
    let answer = worked(root, profile, setup, cancel, |ground, open| {
        let (report, picked) = sieved(ground, open, wide, &junior, &question);
        found = picked;
        report
    })?;
    Ok(reported(answer, &junior, found))
}

/// Adds to the answer what a search found and, when it was edited, the model of the edit.
fn reported(mut answer: Value, junior: &Junior, found: Option<Found>) -> Value {
    let Some(found) = found else {
        return answer;
    };
    let mut files = json!({
        "model": label(&junior.choice),
        "named": found.chosen.named,
        "added": found.chosen.added,
    });
    if !found.words.is_empty() {
        set(&mut files, "words", json!(found.words));
    }
    set(&mut answer, "found", files);
    found.edit.told(&mut answer);
    answer
}

/// The model of the search and its question, refused here when it does not fit that model.
fn preflight(root: &Root, search: &Search<'_>) -> Result<(Junior, Request), Refusal> {
    let junior = searcher(root, search.process)?;
    let question = about(search, &junior)?;
    Ok((junior, question))
}

/// The model of a search with its window.
fn searcher(root: &Root, process: &Process) -> Result<Junior, Refusal> {
    let (choice, _) = run_model(process, "search")?;
    Ok(resolved(process, root, choice, None))
}

/// The question about the outline of the files of `search`.
fn about(search: &Search<'_>, junior: &Junior) -> Result<Request, Refusal> {
    let outline = ask::search_outline(search.request, search.all).map_err(advised)?;
    let (choice, tokens) = (&junior.choice, junior.window.tokens);
    let question = model::search_request(choice, search.request, &outline, tokens);
    fitting(question, junior)
}

/// A question of the search, refused here when it does not fit its model.
fn fitting(question: Result<Request, String>, junior: &Junior) -> Result<Request, Refusal> {
    let question = question.map_err(|reason| Refusal::new("model", &reason, "check the model"))?;
    let (choice, window) = (&junior.choice, &junior.window);
    let (estimate, allowed) = (model::estimate(&question), budget(window.tokens));
    if estimate > allowed {
        let reason = format!(
            "the search question is about {} thousand tokens, at most {} thousand fit {} (window: {})",
            estimate.div_ceil(1000),
            allowed.saturating_div(1000),
            choice.model,
            window.source
        );
        return Err(Refusal::new("files", &reason, SEARCH));
    }
    Ok(question)
}

/// The search and the edit of its files under one watch and one total time.
fn sought(
    ground: &Ground<'_>,
    mut open: Open<'_>,
    search: &Search<'_>,
    junior: &Junior,
    question: &Request,
) -> (Report, Option<Found>) {
    if ground.cancel.load(Ordering::SeqCst) {
        return never_asked();
    }
    model::watched(ground.patience, ground.cancel, |watch| {
        watch.carry();
        picked(watch, ground, &mut open, search, junior, question, None)
    })
}

/// Asks for the words, closes that conversation, keeps the files that hold them and searches
/// these as if the project had no other. One watch and one total time cover all of it.
fn sieved(
    ground: &Ground<'_>,
    mut open: Open<'_>,
    wide: &Wide<'_>,
    junior: &Junior,
    question: &Request,
) -> (Report, Option<Found>) {
    if ground.cancel.load(Ordering::SeqCst) {
        return never_asked();
    }
    model::watched(ground.patience, ground.cancel, |watch| {
        watch.carry();
        let provider = junior.choice.provider;
        let mut spent = Some(Calls::default());
        let reply = match consulted(watch, &mut open, provider, question, &mut spent) {
            Ok(reply) => reply,
            Err(report) => return (*report, None),
        };
        let words = match sift::words(&reply.text) {
            Ok(words) => words,
            Err(refusal) => return (unedited(spent, advised(refusal)), None),
        };
        // The reading is within the same total time and stops by the same flag.
        watch.begin();
        let kept = wide.project.sifted(wide.paths, &words, watch.flag());
        watch.begin();
        if let Some(refusal) = interrupted(watch) {
            return (unedited(spent, refusal), None);
        }
        let (all, second) = match kept.and_then(|kept| within(wide, junior, kept)) {
            Ok(fit) => fit,
            Err(refusal) => return (unedited(spent, refusal), None),
        };
        let search = Search {
            project: wide.project,
            request: wide.request,
            all: &all,
            process: wide.process,
        };
        let before = Some(&reply);
        let (report, found) = picked(watch, ground, &mut open, &search, junior, &second, before);
        (report, found.map(|found| Found { words, ..found }))
    })
}

/// The request and the question about the files that were kept, the best first. The last ones
/// are left out until the question fits the model: names that are not Latin take more tokens
/// than their bytes tell.
fn within(
    wide: &Wide<'_>,
    junior: &Junior,
    mut kept: Vec<(String, String)>,
) -> Result<(Prepared, Request), Refusal> {
    loop {
        let all = ask::narrowed(wide.request, &kept).map_err(advised)?;
        let search = Search {
            project: wide.project,
            request: wide.request,
            all: &all,
            process: wide.process,
        };
        match about(&search, junior) {
            Ok(question) => return Ok((all, question)),
            Err(refusal) if refusal.place == "files" && kept.len() > 1 => {
                kept.truncate(kept.len().saturating_mul(3).saturating_div(4));
            }
            Err(refusal) => return Err(refusal),
        }
    }
}

/// Asks the search once, closes it, chooses among its files and edits them. `before` is the
/// paid call of this run that came before the search, if one did.
fn picked(
    watch: &Watch<'_>,
    ground: &Ground<'_>,
    open: &mut Open<'_>,
    search: &Search<'_>,
    junior: &Junior,
    question: &Request,
    before: Option<&Reply>,
) -> (Report, Option<Found>) {
    let mut calls = Calls::default();
    if before.is_some() {
        calls.add(before);
    }
    let mut spent = Some(calls);
    let provider = junior.choice.provider;
    let reply = match consulted(watch, open, provider, question, &mut spent) {
        Ok(reply) => reply,
        Err(report) => return (*report, None),
    };
    let mut chosen = match ask::found(&reply.text, search.all) {
        Ok(chosen) => chosen,
        Err(refusal) => return (unedited(spent, advised(refusal)), None),
    };
    let found = |chosen, edit| {
        let words = Vec::new();
        Some(Found {
            chosen,
            words,
            edit,
        })
    };
    let (edit, selected, first) = match fitted(ground.root, search, &mut chosen) {
        Ok(fit) => fit,
        Err(refusal) => {
            let report = unedited(spent, advised(refusal));
            return (report, found(chosen, Edited::default()));
        }
    };
    // The opening of the edit, within the same total time.
    watch.begin();
    if let Some(refusal) = interrupted(watch) {
        return (unedited(spent, refusal), found(chosen, Edited::default()));
    }
    let asked: Vec<&Reply> = before.into_iter().chain([&reply]).collect();
    let (report, edit) = edited(
        watch,
        ground,
        open,
        search,
        &selected,
        (edit, first),
        &asked,
    );
    (report, found(chosen, edit))
}

/// One question in a conversation of its own, closed before the return. The call is counted
/// in `spent`; without a usable reply the report of the whole run is given.
fn consulted(
    watch: &Watch<'_>,
    open: &mut Open<'_>,
    provider: &str,
    question: &Request,
    spent: &mut Option<Calls>,
) -> Result<Reply, Box<Report>> {
    let mut heard = None;
    let closed = open(question, watch.flag(), &mut |client| {
        heard = Some(watch.ask(provider, client, question));
    });
    let unlaunched = heard.is_none();
    // An answer already delivered outlives a fault of the closing.
    let reply = heard.unwrap_or_else(|| match closed {
        Err(failure) => watch.ended(provider, Err(failure)),
        Ok(()) => Err("no conversation was opened".to_owned()),
    });
    run::counted(spent, reply).map_err(|refusal| {
        let mut report = unedited(*spent, refusal);
        stopped(watch, unlaunched, &mut report);
        Box::new(report)
    })
}

/// A run cancelled before its first question: nothing is opened.
fn never_asked() -> (Report, Option<Found>) {
    let refusal = Refusal::new("cancelled", "the run was cancelled", "ask again");
    (unedited(Some(Calls::default()), refusal), None)
}

/// Why the run stops between two conversations, if it does.
fn interrupted(watch: &Watch<'_>) -> Option<Refusal> {
    let halt = watch.halted()?;
    let (place, next) = match halt {
        Halt::Cancelled => ("cancelled", "ask again"),
        Halt::Silent | Halt::Overdue => ("model", "check the model"),
    };
    Some(Refusal::new(place, &watch.reason(halt), next))
}

/// The edit of the chosen files as if the lead had named them: the model by their languages and
/// its step when the named files alone need it. Added files are left out from the end while the
/// request is above `SMALL` or the window; named files are never left out.
fn fitted(
    root: &Root,
    search: &Search<'_>,
    chosen: &mut Chosen,
) -> Result<(Junior, Prepared, Request), Refusal> {
    let build = |chosen: &Chosen| -> Result<(Junior, Prepared), Refusal> {
        let selected = ask::selected(search.request, search.all, chosen)?;
        let junior = choose(search.process, root, measured(&selected)?.as_ref(), true)?;
        Ok((junior, selected))
    };
    let named = Chosen {
        added: Vec::new(),
        ..chosen.clone()
    };
    let stepped = build(&named)?.0.reason.is_some();
    loop {
        let (junior, selected) = build(chosen)?;
        let (choice, window) = (&junior.choice, &junior.window);
        let shown = measured(&selected)?;
        let first = model::request(choice, &shown.text, window.tokens)
            .map_err(|reason| Refusal::new("model", &reason, "check the model"))?;
        let large = model::estimate(&first) > budget(window.tokens.min(SMALL));
        let widened = junior.reason.is_some() && !stepped;
        if (large || widened) && chosen.added.pop().is_some() {
            continue;
        }
        sized(&shown.text, &shown.files, choice, window)?;
        drop(shown);
        return Ok((junior, selected, first));
    }
}

/// The request whose size counts: large modules without a routine, the others whole.
fn measured(selected: &Prepared) -> Result<Cow<'_, Prepared>, Refusal> {
    Ok(least(selected)?.map_or(Cow::Borrowed(selected), Cow::Owned))
}

/// The report of a search after which no edit is opened.
fn unedited(spent: Option<Calls>, refusal: Refusal) -> Report {
    Report {
        route: Route::Delegated,
        spent,
        failure: Some(refusal),
        ..Report::default()
    }
}

/// The same fault with the advice to find the files without the model.
fn advised(refusal: Refusal) -> Refusal {
    Refusal {
        next: SEARCH.to_owned(),
        ..refusal
    }
}

/// The model as the answer and the variable name it.
fn label(choice: &Choice) -> String {
    let name = format!("{}:{}", choice.provider, choice.model);
    match &choice.effort {
        Some(effort) => format!("{name}:{effort}"),
        None => name,
    }
}

/// What the work of a locked and ready run stands on.
struct Ground<'a> {
    before: crate::defaults::Baseline,
    root: &'a Root,
    profile: &'a Profile,
    isolation: &'a Isolation,
    folders: Dirs<'a>,
    cancel: &'a AtomicBool,
    patience: model::Patience,
}

impl Ground<'_> {
    fn real<'m>(&'m self, model: Model<'m>) -> Real<'m> {
        Real::new(
            self.root,
            self.profile,
            self.isolation,
            self.folders,
            self.cancel,
            model,
        )
        .with_baseline(&self.before)
    }
}

/// One conversation for the whole run: opened for the first question and closed after the
/// last check and restore.
fn converse(
    ground: &Ground<'_>,
    mut open: Open<'_>,
    prepared: &Prepared,
    junior: &Junior,
    first: &Request,
) -> Report {
    if ground.cancel.load(Ordering::SeqCst) {
        // A cancelled run asks nothing, so nothing is opened.
        let none = |_: &str| Err("the run was cancelled".to_owned());
        return answers(ground, Box::new(none), prepared, junior);
    }
    model::watched(ground.patience, ground.cancel, |watch| {
        conversation(watch, ground, &mut open, prepared, junior, first)
    })
}

/// The conversation of the edit under `watch`.
fn conversation(
    watch: &Watch<'_>,
    ground: &Ground<'_>,
    open: &mut Open<'_>,
    prepared: &Prepared,
    junior: &Junior,
    first: &Request,
) -> Report {
    let mut done = None;
    let closed = open(first, watch.flag(), &mut |client| {
        let model = adapter(watch, client, junior, first);
        done = Some(answers(ground, model, prepared, junior));
    });
    let unlaunched = done.is_none();
    let mut report = done.unwrap_or_else(|| {
        // The launch failed: the first question meets the failure and counts as asked.
        let mut failure = closed.err();
        let unopened = move |_: &str| match failure.take() {
            Some(failure) => watch.ended(junior.choice.provider, Err(failure)),
            None => Err("no conversation was opened".to_owned()),
        };
        answers(ground, Box::new(unopened), prepared, junior)
    });
    stopped(watch, unlaunched, &mut report);
    report
}

/// Each new text is one more turn of the same client, a continuation of the first.
fn adapter<'s>(
    watch: &'s Watch<'_>,
    client: &'s mut dyn Client,
    junior: &'s Junior,
    first: &'s Request,
) -> Model<'s> {
    Box::new(move |text: &str| {
        let (choice, window) = (&junior.choice, &junior.window);
        let request = model::request(choice, text, window.tokens)?;
        request
            .continues(first)
            .map_err(|fault| format!("{}: {}. {}", fault.place, fault.reason, fault.next))?;
        watch.ask(choice.provider, client, &request)
    })
}

/// The checked edit with the given model; its checks and restores are done on return.
fn answers(ground: &Ground<'_>, model: Model<'_>, prepared: &Prepared, junior: &Junior) -> Report {
    let (choice, window) = (&junior.choice, &junior.window);
    let mut real = ground.real(model);
    run::delegate_within(&mut real, prepared, Limits { attempts: 3 }, choice, window)
}

/// Adds what the words of a reply do not keep: what ended the wait and the payment of a
/// failed call. `unlaunched` says that no conversation was opened.
fn stopped(watch: &Watch<'_>, unlaunched: bool, report: &mut Report) {
    let Some(failure) = report.failure.as_mut() else {
        return;
    };
    let (halt, failed) = (watch.halted(), watch.failed());
    if let Some(halt) = halt.filter(|_| failure.place == "payment") {
        // The stop hides a paid call behind an unknown payment.
        let payment = match failed {
            Some((Spent::Yes, _)) => "the call was paid",
            _ => &failure.reason,
        };
        failure.reason = format!("{}; {payment}", watch.reason(halt));
    }
    match failed {
        Some((Spent::Yes, _)) => {
            report.spent = None;
            PAID.clone_into(&mut failure.next);
        }
        Some((Spent::No, unable)) if (unlaunched || unable) && halt != Some(Halt::Cancelled) => {
            BYPASS.clone_into(&mut failure.next);
        }
        _ => {}
    }
}

/// Place the patch before taking the work lock, after any necessary recovery.
fn patched<'a>(
    project: &Project,
    input: &mut dyn Read,
    cancel: &'a AtomicBool,
    setup: impl FnOnce(Option<&Junior>) -> Result<Setup<'a>, Refusal>,
) -> Result<Value, Refusal> {
    let patch = answered(input, "patch", "send the whole patch on standard input")?;
    let paths = patch.lines().filter_map(|line| line.strip_prefix(UPDATE));
    let paths: Vec<&str> = paths.map(str::trim).collect();
    let (profile, files) = project
        .editable(&paths)
        .map_err(|refusal| update_failure(&patch, &paths, refusal))?;
    // From here on a refusal can name the checks that did not run.
    let direct = || -> Result<Value, Refusal> {
        whole(&patch, &files)?;
        let changed = hunks::apply(&patch, &files)
            .map_err(|refusal| section_failure(&patch, &files, refusal))?;
        let setup = setup(None)?;
        worked(project.root(), profile, setup, cancel, |ground, _| {
            let none = |_: &str| Err("a direct edit asks no model".to_owned());
            run::patch(&mut ground.real(Box::new(none)), changed)
        })
    };
    Ok(direct().unwrap_or_else(|refusal| unasked(&refusal, Some(profile))))
}

/// Locks the project, proves the checks ready, then does the work and tells its report.
fn worked<'a>(
    root: &Root,
    profile: &Profile,
    setup: Setup<'a>,
    cancel: &'a AtomicBool,
    work: impl FnOnce(&Ground<'_>, Open<'a>) -> Report,
) -> Result<Value, Refusal> {
    let Setup {
        name,
        open,
        isolation,
        folder,
        folders,
        witness,
        warn,
        patience,
    } = setup;
    let _guard = clean_lock(root, &folder)?;
    let witness = (witness.0.as_path(), witness.1.as_slice());
    let dirs = Dirs {
        locks: &folder,
        programs: &folders,
    };
    let plan = host::preflight(profile, root.path(), &isolation, dirs, witness, cancel).map_err(
        |failure| {
            let (reason, next) = match failure {
                host::Readiness::MissingTool(reason) => (reason, run::UNSTARTED),
                host::Readiness::Other(reason) => (reason, "fix what the reason names"),
            };
            Refusal::new("ready", &reason, next)
        },
    )?;
    if isolation == Isolation::None {
        warn(WARNING);
    }
    // One immutable baseline per request, under the same lock, before opening a
    // model session. A failed probe is not something a paid retry should repair.
    let before = plan.baseline(root.path(), cancel).map_err(|reason| {
        Refusal::new(
            "baseline",
            &reason,
            "check the observer on the original project",
        )
    })?;
    let ground = Ground {
        before,
        root,
        profile,
        isolation: &isolation,
        folders: dirs,
        cancel,
        patience,
    };
    let report = work(&ground, open);
    Ok(told(&report, name.as_deref(), &isolation, profile))
}

/// An ASCII-only pipe may have replaced letters with question marks. A genuine
/// non-ASCII character rules out that conversion of the whole patch.
fn whole(patch: &str, files: &[(&str, String)]) -> Result<(), Refusal> {
    if !patch.is_ascii() {
        return Ok(());
    }
    let mut text = None;
    let lost = patch.lines().any(|line| {
        if let Some(path) = line.strip_prefix(UPDATE) {
            let found = files.iter().find(|file| file.0 == path.trim());
            text = found.map(|file| file.1.as_str());
            return false;
        }
        let pair = text.zip(line.strip_prefix('+'));
        pair.is_some_and(|(text, added)| garbled(added, |run| text.contains(run)))
    });
    if !lost {
        return Ok(());
    }
    Err(Refusal::new(
        "input",
        &format!("??? is not in the file. {LOSS}"),
        UTF8_PIPE,
    ))
}

/// A run of three or more question marks that is not known from the original.
fn garbled(line: &str, known: impl Fn(&str) -> bool) -> bool {
    line.split(|sign| sign != '?')
        .any(|run| run.len() >= 3 && !known(run))
}

const LOSS: &str = "The text may have lost its letters on the way: Windows PowerShell 5.1 can replace non-ASCII characters with ? when piping input.";
const UTF8_PIPE: &str = "set $OutputEncoding to UTF-8 ($OutputEncoding = [Text.Encoding]::UTF8) in the same PowerShell command";

fn retry_original(mut refusal: Refusal) -> Refusal {
    refusal.reason.push_str(". ");
    refusal.reason.push_str(LOSS);
    refusal.next.push_str("; retry from the original input: ");
    refusal.next.push_str(UTF8_PIPE);
    refusal
}

fn update_failure(patch: &str, paths: &[&str], refusal: Refusal) -> Refusal {
    if patch.is_ascii()
        && refusal.reason == "the profile does not allow to edit this file"
        && paths.contains(&refusal.place.as_str())
        && garbled(&refusal.place, |_| false)
    {
        return retry_original(refusal);
    }
    refusal
}

/// Inspect only the section named by the placement failure. Like hunks::parse,
/// count an implicit first section only if a line precedes the first @@.
fn section_failure(patch: &str, files: &[(&str, String)], refusal: Refusal) -> Refusal {
    if refusal.reason != "the place is not found" || !patch.is_ascii() {
        return refusal;
    }
    let target = files.iter().find_map(|(path, text)| {
        let suffix = refusal
            .place
            .strip_prefix(*path)?
            .strip_prefix(" section ")?;
        let (number, _) = suffix.split_once(" (")?;
        Some((*path, text, number.parse::<usize>().ok()?))
    });
    let Some((path, text, wanted)) = target else {
        return refusal;
    };
    let mut lines = patch.lines();
    let header = |line: &str| {
        line.strip_prefix(UPDATE)
            .is_some_and(|name| name.trim() == path)
    };
    if !lines.any(header) {
        return refusal;
    }
    let mut section = 0_usize;
    for line in lines {
        if line.starts_with("*** ") {
            break;
        }
        if line.starts_with("@@") {
            section = section.saturating_add(1);
            continue;
        }
        section = section.max(1);
        if section == wanted {
            if let Some(old) = line.strip_prefix(['-', ' ']) {
                if garbled(old, |run| text.contains(run))
                    || (old.contains('?') && text.lines().any(|line| blurred(old, line)))
                {
                    return retry_original(refusal);
                }
            }
        }
    }
    refusal
}

/// Whether `lost` is `line` whose letters outside ASCII became question marks.
fn blurred(lost: &str, line: &str) -> bool {
    let line = line.trim_start_matches('\u{feff}');
    if line.is_ascii() {
        return false;
    }
    let shown = line.chars().map(|sign| match sign.is_ascii() {
        true => sign,
        false => '?',
    });
    shown.eq(lost.chars())
}

#[test]
fn utf8_patch_preserves_questions() -> Result<(), Refusal> {
    let input = "\u{feff}*** Update File: файл.txt\n-старое\n+Привет ???\n";
    let patch = answered(&mut input.as_bytes(), "patch", "retry")?;
    let files = [("файл.txt", "старое\n".to_owned())];
    whole(&patch, &files)?;
    let changed = hunks::apply(&patch, &files)?;
    assert_eq!(
        changed.first().map(|file| file.new.as_str()),
        Some("Привет ???\n")
    );
    Ok(())
}

#[test]
fn ascii_patch_guard() -> Result<(), Refusal> {
    let files = [
        ("a", "old\nwhy ???\n".to_owned()),
        ("b", "old\n".to_owned()),
    ];
    whole(
        "*** Update File: a\n-old\n+???\n*** Update File: b\n-old\n+? ??\n",
        &files,
    )?;
    let patch = "*** Update File: a\n-old\n+???\n*** Update File: b\n-old\n+???\n";
    let Err(refusal) = whole(patch, &files) else {
        return Err(Refusal::new(
            "b",
            "a run known only in a must not pass in b",
            "check per-file matching",
        ));
    };
    assert_eq!(refusal.place, "input");
    assert!(refusal.reason.contains("lost its letters"));
    assert!(refusal.reason.contains("Windows PowerShell 5.1"));
    assert_eq!(refusal.next, "set $OutputEncoding to UTF-8 ($OutputEncoding = [Text.Encoding]::UTF8) in the same PowerShell command");
    Ok(())
}

#[test]
fn damaged_update_path() {
    let patch = "*** Update File: ???.txt\n-old\n+new\n";
    let paths = ["???.txt"];
    let reason = "the profile does not allow to edit this file";
    let original = Refusal::new("???.txt", reason, "edit only files of one profile");
    let failure = update_failure(patch, &paths, original.clone());
    assert_eq!(failure.place, original.place);
    assert!(failure.reason.starts_with(reason));
    assert!(failure.reason.contains("Windows PowerShell 5.1"));
    assert!(failure.next.starts_with(&original.next));
    assert!(failure.next.contains("original input"));
    assert!(failure.next.contains(UTF8_PIPE));
    let other = Refusal::new("other.txt", reason, "retry");
    assert_eq!(update_failure(patch, &paths, other.clone()), other);
    let binary = Refusal::new("???.txt", "the file is not UTF-8", "retry");
    assert_eq!(update_failure(patch, &paths, binary.clone()), binary);
}

#[test]
fn damaged_old_text() -> Result<(), &'static str> {
    let files = [("a", "first\nПривет\nlast\n".to_owned())];
    for patch in [
        "*** Update File: a\n-first\n+one\n@@\n-??????\n+two\n",
        "*** Update File: a\n@@\n ??????\n-last\n+two\n",
    ] {
        let Err(original) = hunks::apply(patch, &files) else {
            return Err("damaged text must not match");
        };
        let failure = section_failure(patch, &files, original.clone());
        assert_eq!(failure.place, original.place);
        assert!(failure.reason.starts_with(&original.reason));
        assert!(failure.reason.contains("Windows PowerShell 5.1"));
        assert!(failure.next.starts_with(&original.next));
        assert!(failure.next.contains("original input"));
        assert!(failure.next.contains(UTF8_PIPE));
    }
    for patch in [
        "*** Update File: a\n-missing\n+one\n@@\n-??????\n+two\n",
        "*** Update File: a\n@@ missing\n-??????\n+two\n",
        "*** Update File: a\n-missing\n+???\n",
        "*** Update File: a\n-??\n+two\n",
    ] {
        let Err(original) = hunks::apply(patch, &files) else {
            return Err("unmatched patch must still fail");
        };
        assert_eq!(section_failure(patch, &files, original.clone()), original);
    }
    Ok(())
}

/// The patch of the lead: UTF-8 with an optional BOM, within the limit.
fn answered(input: &mut dyn Read, what: &str, next: &str) -> Result<String, Refusal> {
    let refused = |reason: &str| Refusal::new("input", reason, next);
    let mut bytes = Vec::new();
    input
        .take(INPUT.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| refused(&error.to_string()))?;
    if bytes.len() as u64 > INPUT {
        return Err(refused(&format!("the {what} is longer than 1 MiB")));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| refused(&format!("the {what} is not UTF-8")))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn told(report: &Report, model: Option<&str>, isolation: &Isolation, profile: &Profile) -> Value {
    let (route, model) = match report.route {
        Route::Direct => ("direct", None),
        Route::Delegated => ("delegated", model),
    };
    let files: Vec<Value> = report.changed.iter().map(counted).collect();
    let untested = not_run(profile, report);
    let kept = match isolation {
        Isolation::Host => "host",
        Isolation::Client(_) => "codex",
        Isolation::None => "none",
    };
    let mut answer = json!({
        "ok": report.failure.is_none(),
        "state": report.state,
        "route": route,
        "model": model,
        "attempts": report.attempts,
        "spent": spent(report.spent),
        "files": files,
        "checks": report.checks,
        "not_run": untested,
        "isolation": kept,
        "diff": run::diff(&report.changed, DIFF),
    });
    if *isolation == Isolation::None {
        set(&mut answer, "warning", json!(WARNING));
    }
    if profile.format().is_some() {
        set(&mut answer, "formatter", json!("ignored"));
    }
    match &report.failure {
        Some(refusal) => explain(&mut answer, refusal),
        None if untested.is_empty() => set(&mut answer, "next", json!(APPLIED)),
        None => {
            let names = untested.join(", ");
            let next = format!("{APPLIED} Name what was not tested: {names}.");
            set(&mut answer, "next", json!(next));
        }
    }
    // A draft fits only the files that a failed do has put back.
    let fits = report.route == Route::Delegated && report.state == "unchanged";
    let draft = report.draft.as_ref();
    match draft.filter(|_| fits && report.failure.is_some()) {
        Some(Ok(text)) => set(&mut answer, "draft", json!(text)),
        Some(Err(reason)) => set(&mut answer, "draft_omitted", json!(reason)),
        None => {}
    }
    answer
}

/// The sum over the calls; an unknown payment is a word, never zeros.
fn spent(calls: Option<Calls>) -> Value {
    let Some(calls) = calls else {
        return json!("unknown");
    };
    json!({
        "calls": calls.count,
        "input": calls.input,
        "cached": calls.cached,
        "output": calls.output,
    })
}

/// The checks of the profile, in its order, that did not start or did not finish.
fn not_run(profile: &Profile, report: &Report) -> Vec<String> {
    let mut names = Vec::new();
    for check in profile.checks() {
        let passed = report.checks.contains(&check.name);
        if !passed && report.failed.as_ref() != Some(&check.name) {
            names.push(check.name.clone());
        }
    }
    names
}

/// A refusal before the first question: nothing was asked or paid, and no check of a known
/// profile ran.
fn unasked(refusal: &Refusal, profile: Option<&Profile>) -> Value {
    let report = Report::default();
    let mut answer = refused(refusal);
    set(&mut answer, "attempts", json!(report.attempts));
    set(&mut answer, "spent", spent(report.spent));
    if let Some(profile) = profile {
        set(&mut answer, "not_run", json!(not_run(profile, &report)));
    }
    answer
}

fn counted(file: &Changed) -> Value {
    json!({"path": file.path, "added": file.added(), "removed": file.removed()})
}

fn set(answer: &mut Value, key: &str, value: Value) {
    if let Some(object) = answer.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

fn refused(refusal: &Refusal) -> Value {
    let mut answer = json!({"ok": false, "state": Report::default().state});
    explain(&mut answer, refusal);
    answer
}

/// Place, reason and next step; an absolute path is told only inside the reason.
fn explain(answer: &mut Value, refusal: &Refusal) {
    let Refusal {
        place,
        reason,
        next,
    } = refusal;
    let (place, reason) = if Path::new(place).is_absolute() {
        ("folder", format!("{place}: {reason}"))
    } else {
        (place.as_str(), reason.clone())
    };
    set(answer, "place", json!(place));
    set(answer, "reason", json!(reason));
    set(answer, "next", json!(next));
}

fn store_fault(fault: Fault) -> Refusal {
    store_error(&fault.to_string())
}

fn lost(reason: &str) -> Refusal {
    Refusal::new("folders", reason, "set the variables of the user folders")
}

/// Where install puts the program, and the settings folders of the assistants.
fn places(process: &Process) -> Result<Places, Refusal> {
    let home = process.home();
    let home = home.ok_or_else(|| lost("the home folder is unknown"))?;
    let settings = |name, usual| process.folder(name).unwrap_or_else(|| home.join(usual));
    Ok(Places {
        program: process.program.clone(),
        folder: data(process)?.join("bin"),
        clients: vec![
            (Host::Codex, settings("CODEX_HOME", ".codex")),
            (Host::ClaudeCode, settings("CLAUDE_CONFIG_DIR", ".claude")),
            (Host::FreeHand, settings("FREEHAND_HOME", ".freehand")),
        ],
        windows: cfg!(windows),
    })
}

/// The own folder in the user data.
fn data(process: &Process) -> Result<PathBuf, Refusal> {
    let data = if cfg!(windows) {
        process.folder("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        let home = process.folder("HOME");
        home.map(|home| home.join("Library/Application Support"))
    } else {
        let home = || process.folder("HOME").map(|home| home.join(".local/share"));
        process.folder("XDG_DATA_HOME").or_else(home)
    };
    let data = data.ok_or_else(|| lost("the user data folder is unknown"))?;
    Ok(data.join(FOLDER))
}

/// Locks and undo records must stay in user data, even if it is read-only.
fn neutral(process: &Process) -> Result<PathBuf, Refusal> {
    let path = data(process).map_err(|error| store_error(&error.reason))?;
    world::open_folder(&path).map_err(store_fault)?;
    match host::probe(&path) {
        Probe::Written => Ok(path),
        Probe::Denied => Err(store_error("writing to user data was denied")),
        Probe::Faulty(reason) => Err(store_error(&reason)),
    }
}

fn store_error(reason: &str) -> Refusal {
    Refusal::new(
        "recovery",
        &format!("cannot access the undo folder: {reason}"),
        "check the user data and temporary folders before retrying",
    )
}

const BACK: &str = "The files listed in recovered were put back after an interrupted edit.";

/// The legacy location is evidence of an interrupted edit, never a source of bytes.
fn pending_store(project: &Root, process: &Process) -> Result<Option<Root>, Refusal> {
    let data = data(process).map_err(|error| store_error(&error.reason))?;
    let temp = process.temporary.join(FOLDER);
    let inspect = |path: &Path| -> Result<Option<Root>, Refusal> {
        let folder = match zodchi_disk::open(path) {
            Ok(folder) => folder,
            Err(fault) if fault.kind == Kind::Missing => return Ok(None),
            Err(fault) => return Err(store_error(&fault.to_string())),
        };
        Ok(world::pending(project, &folder)?.then_some(folder))
    };
    let trusted = inspect(&data)?;
    let legacy = inspect(&temp)?;
    let destination = world::destination(&data)?;
    let temporary = world::destination(&temp)?;
    if let Some(folder) = legacy {
        let name =
            world::named(project, "undo").map_err(|error| store_error(&error.to_string()))?;
        let record = folder.path().join(name);
        let why = if trusted.is_some() && destination != temporary {
            "two undo records are pending; legacy temporary undo record"
        } else {
            "untrusted legacy temporary undo record"
        };
        return Err(Refusal::new(
            "recovery",
            &format!("{why}: {}", record.display()),
            "Stop. Back up all undo records and project files. Manually compare them privately and decide what to keep before moving the temporary record aside.",
        ));
    }
    world::external(project, &destination)?;
    if destination.starts_with(&temporary) {
        return Err(store_error("user data is in the temporary undo folder"));
    }
    Ok(trusted)
}

fn isolation(process: &Process, root: &Root) -> Result<Isolation, Refusal> {
    let home = process.home();
    let home = home.ok_or_else(|| lost("the home folder is unknown"))?;
    let folders = process.programs();
    let client = model::codex_path(&folders).ok();
    // The provider returns a canonical path; Root::path may omit the Windows verbatim prefix.
    let project = zodchi_disk::resolve(root.path())
        .map_err(|_| lost("the project path cannot be resolved"))?;
    if client
        .as_ref()
        .is_some_and(|program| program.starts_with(&project))
    {
        return Err(Refusal::new(
            "isolation",
            "a program inside the project cannot supply its sandbox",
            "use an installed Codex outside the project",
        ));
    }
    let names = host::marks(&process.variables);
    host::isolation(&home, client, names)
        .map_err(|reason| Refusal::new("isolation", &reason, "check the home folder"))
}

/// Use the isolation that was reviewed, not another probe after consent.
#[allow(clippy::result_large_err)]
fn runtime<'a>(
    process: &Process,
    junior: Option<&Junior>,
    isolation: Isolation,
) -> Result<Setup<'a>, Refusal> {
    let folders = process.programs();
    let neutral = neutral(process)?;
    let open = || world::open_folder(&neutral).map_err(store_fault);
    let (name, session): (Option<String>, Open<'a>) = if let Some(junior) = junior {
        let name = label(&junior.choice);
        let (cwd, path) = (open()?, folders.clone());
        let talk =
            move |first: &Request, stop: &AtomicBool, body: &mut dyn FnMut(&mut dyn Client)| {
                model::session(&first.parts().provider, first, &cwd, &path, stop, body)
            };
        (Some(name), Box::new(talk))
    } else {
        let none = |_: &Request, _: &AtomicBool, _: &mut dyn FnMut(&mut dyn Client)| Ok(());
        (None, Box::new(none))
    };
    Ok(Setup {
        name,
        open: session,
        patience: model::Patience::default(),
        isolation,
        folder: open()?,
        folders,
        witness: (process.program.clone(), vec!["isolated".to_owned()]),
        warn: Box::new(|line: &str| writeln!(std::io::stderr(), "{line}").unwrap_or(())),
    })
}
