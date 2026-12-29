//! The check by bsl-analyzer, played by the runner itself under the name of the analyzer.
//!
//! The fake reads two optional files of the project: `lint-case` names a prepared report,
//! `lint-argv` holds the arguments expected after the command, one per line. Without a case
//! the lines of the modules decide: `!parse` and `!twice` mark the two counted faults.
//! Every start must name last the configuration of Community, unless it has its own.

use crate::host::{check, profile, runner, Folder};
use crate::Case;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR_STR};
use std::process::{Command, ExitCode};
use std::sync::atomic::AtomicBool;
use zodchi_community::command::Process;
use zodchi_community::edits::Changed;
use zodchi_community::host::{checks, edited, ready, Dirs, Edit, Isolation};
use zodchi_community::lint::{application, faults, module};
use zodchi_community::run::{Outcome, Reply, World};
use zodchi_disk::{open_fleeting, Root};

pub const CASES: &[Case] = &[
    ("community-lint-verdict", verdict),
    ("community-lint-scope", scope),
    ("community-lint-codes", codes),
    ("community-lint-config", config),
    ("community-lint-application", application_first),
];

pub(crate) const CASE: &str = "lint-case";
pub(crate) const EXPECTED: &str = "lint-argv";
const COMMAND: [&str; 5] = ["analyze", "-s", ".", "--format", "jsonl"];
const START: &str = r#"{"type":"start"}"#;
/// The folder of the locks lies beside the analyzer, so that the fake knows where to look.
const LOCKS: &str = "locks";
const CONFIG: &str = "bsl-analyzer.toml";
const SETTINGS: &str = "[platform_help]\nsource = \"none\"\n";
/// The configuration that a check names itself, also joined to its option.
const OWN: &str = "own.toml";
const OWN_JOINED: &str = "--config=own.toml";

/// The lines of a report and the exit code.
type Answer = (Vec<Vec<u8>>, u8);

/// The runner staged as bsl-analyzer in a folder of its own, outside every project.
pub(crate) struct Analyzer {
    // Closed before the folder is removed.
    root: Root,
    /// The folder of the locks; none only while it is removed.
    locks: Option<Root>,
    folder: Folder,
}

impl Analyzer {
    pub(crate) fn new() -> Analyzer {
        let folder = Folder::new();
        let root = open_fleeting(&folder.path).unwrap();
        let staged = Command::new(std::env::current_exe().unwrap())
            .args(["--child", "stage-analyzer"])
            .current_dir(&folder.path)
            .status()
            .unwrap();
        assert!(staged.success(), "analyzer staging failed: {staged}");
        root.make_folder(Path::new(LOCKS)).unwrap();
        let locks = Some(open_fleeting(&folder.path.join(LOCKS)).unwrap());
        Analyzer {
            root,
            locks,
            folder,
        }
    }

    pub(crate) fn locks(&self) -> &Root {
        self.locks.as_ref().unwrap()
    }

    /// The folder in which the program is found, as in PATH.
    pub(crate) fn folder(&self) -> PathBuf {
        self.folder.path.clone()
    }

    /// The check of a profile that init finds.
    pub(crate) fn command() -> String {
        let argv = ["bsl-analyzer", "analyze", "-s", ".", "--format", "jsonl"];
        check("lint", &argv, 60_000, &[])
    }
}

impl Analyzer {
    /// Puts the application beside the launcher, which then cannot be started.
    fn behind(&self) {
        let mut launcher = self.root.pin(Path::new(&file_name())).unwrap();
        self.root
            .move_new(&mut launcher, Path::new(&app_name()))
            .unwrap();
        self.root
            .stage(Path::new(&file_name()), b"no program", 0o755)
            .unwrap();
    }
}

fn app_name() -> String {
    format!("bsl-analyzer-app{}", std::env::consts::EXE_SUFFIX)
}

impl Drop for Analyzer {
    fn drop(&mut self) {
        remove(&self.root, &app_name());
        if let Some(locks) = self.locks.take() {
            remove(&locks, CONFIG);
        }
        self.root.remove_folder(Path::new(LOCKS)).unwrap_or(());
        remove(&self.root, &file_name());
    }
}

fn file_name() -> String {
    format!("bsl-analyzer{}", std::env::consts::EXE_SUFFIX)
}

fn remove(root: &Root, name: &str) {
    if let Ok(pin) = root.pin(Path::new(name)) {
        root.remove(pin).unwrap_or(());
    }
}

/// What the runner does when it is started as the analyzer.
pub fn fake(arguments: &[String]) -> ExitCode {
    if let [command, mode, case] = arguments {
        if command == "analyze" && mode == "--fixture-pull" {
            return match serve_pull(case) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            };
        }
    }
    match answer(arguments) {
        Ok((lines, code)) => match emit(&lines) {
            Ok(()) => ExitCode::from(code),
            Err(_) => ExitCode::FAILURE,
        },
        Err(reason) => match writeln!(std::io::stderr(), "{reason}") {
            Ok(()) => ExitCode::from(9),
            Err(_) => ExitCode::FAILURE,
        },
    }
}

fn emit(lines: &[Vec<u8>]) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    for line in lines {
        out.write_all(line)?;
        writeln!(out)?;
    }
    out.flush()
}

fn answer(arguments: &[String]) -> Result<Answer, String> {
    let given: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let rest = given
        .strip_prefix(&COMMAND[..])
        .ok_or_else(|| format!("unexpected arguments {given:?}"))?;
    let (scope, extra) = match rest {
        // A configuration of the check's own arrives alone, as the profile wrote it.
        ["-c" | "--config", OWN] | [OWN_JOINED] => (&[][..], rest),
        _ => {
            let scope = configured(rest)?;
            (scope, scope)
        }
    };
    let listed = match scope {
        [] => None,
        ["--incremental", "--changed-files", list] => Some(*list),
        _ => return Err(format!("unexpected scope {scope:?}")),
    };
    if let Ok(expected) = std::fs::read_to_string(EXPECTED) {
        if expected != extra.join("\n") {
            return Err(format!("expected {expected:?}, given {extra:?}"));
        }
    }
    // The real analyzer names files by their canonical paths.
    let root = std::fs::canonicalize(".").map_err(|error| error.to_string())?;
    let root = root.to_str().ok_or("the folder is not UTF-8")?;
    match std::fs::read_to_string(CASE) {
        Ok(case) => prepared(&case, root),
        Err(_) => marked(listed, root),
    }
}

/// The arguments before the configuration, which Community adds last and only once: its
/// file in the folder of the locks, with its exact text.
fn configured<'a, 'b>(given: &'a [&'b str]) -> Result<&'a [&'b str], String> {
    let [scope @ .., "-c", file] = given else {
        return Err(format!("no configuration in {given:?}"));
    };
    let named = |word: &&str| word.starts_with("-c") || word.starts_with("--config");
    if scope.iter().any(named) {
        return Err(format!("two configurations in {given:?}"));
    }
    let program = std::env::current_exe().map_err(|error| error.to_string())?;
    let expected = program.with_file_name(LOCKS).join(CONFIG);
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    let path = Path::new(file);
    if !path.is_absolute() || real(path) != real(&expected) {
        return Err(format!("{file} is not {}", expected.display()));
    }
    match std::fs::read_to_string(path) {
        Ok(text) if text == SETTINGS => Ok(scope),
        other => Err(format!("{file} holds {other:?}")),
    }
}

fn done(total: usize, failed: usize) -> String {
    format!(r#"{{"type":"done","total_files":{total},"failed_files":{failed}}}"#)
}

fn diagnostic(code: &str, message: &str, line: usize) -> String {
    format!(
        r#"{{"code":{code:?},"message":{message:?},"severity":"Critical","start_line":{line}}}"#
    )
}

fn file_event(root: &str, name: &str, found: &[String]) -> String {
    let name = name.replace('/', MAIN_SEPARATOR_STR);
    let path = format!("{root}{MAIN_SEPARATOR_STR}{name}");
    let found = found.join(",");
    format!(r#"{{"type":"file","path":{path:?},"diagnostics":[{found}]}}"#)
}

/// A prepared report; every bad one holds a fault before what spoils it.
fn prepared(case: &str, root: &str) -> Result<Answer, String> {
    let parse = |message: &str, line| diagnostic("ParseError", message, line);
    let style = diagnostic("LineTooLong", "style", 0);
    let one = |name: &str, found: &[String]| vec![file_event(root, name, found)];
    let mut body = one("a.bsl", &[parse("broken", 2)]);
    let (mut end, mut code) = (Some(done(1, 0)), 0);
    match case {
        "style" => body = one("a.bsl", &[style]),
        "faults" => {
            let twice = diagnostic("DuplicateMethodDeclaration", "declared twice", 10);
            body = one("sub/a.bsl", &[parse("bad\nline", 0), style, twice]);
        }
        "many" => {
            let found: Vec<String> = (0..25).map(|line| parse("broken", line)).collect();
            body = one("a.bsl", &found);
        }
        "large" => {
            let mut found = vec![style; 4_000];
            found.push(parse("broken", 2));
            body = one("a.bsl", &found);
        }
        "huge" => {
            let long = diagnostic("LineTooLong", &"x".repeat(1 << 20), 0);
            body.resize(18, file_event(root, "b.bsl", &[long]));
        }
        "json" => body.push("{not json".to_owned()),
        "utf8" => {}
        "cut" => end = None,
        "zero" => end = Some(done(0, 0)),
        "failed" => end = Some(done(1, 1)),
        "code" => code = 3,
        other => return Err(format!("unknown case {other}")),
    }
    let mut lines: Vec<Vec<u8>> = std::iter::once(START.to_owned())
        .chain(body)
        .chain(end)
        .map(String::into_bytes)
        .collect();
    if case == "utf8" {
        lines.insert(1, vec![0xff]);
    }
    Ok((lines, code))
}

/// Faults by the marks in the listed modules, or in all modules of the folder.
fn marked(listed: Option<&str>, root: &str) -> Result<Answer, String> {
    let names: Vec<String> = match listed {
        Some(list) => list.split(',').map(str::to_owned).collect(),
        None => modules()?,
    };
    let mut lines = vec![START.as_bytes().to_vec()];
    for name in &names {
        let text = std::fs::read_to_string(name).map_err(|error| format!("{name}: {error}"))?;
        let found: Vec<String> = text
            .lines()
            .enumerate()
            .filter_map(|(line, text)| {
                let marks = [
                    ("!parse", "ParseError"),
                    ("!twice", "DuplicateMethodDeclaration"),
                    ("!bare", "UnresolvedBareCall"),
                    ("!method", "UnresolvedMethodCall"),
                ];
                let (_, code) = marks.into_iter().find(|(mark, _)| text.contains(mark))?;
                Some(diagnostic(code, code, line))
            })
            .collect();
        lines.push(file_event(root, name, &found).into_bytes());
    }
    lines.push(done(names.len(), 0).into_bytes());
    Ok((lines, 0))
}

fn modules() -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(".").map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if module(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// A project that holds only what the fake reads.
struct Project {
    root: Root,
    folder: Folder,
}

impl Project {
    fn new() -> Project {
        let folder = Folder::new();
        let root = open_fleeting(&folder.path).unwrap();
        Project { root, folder }
    }

    fn put(&self, name: &str, text: &str) {
        remove(&self.root, name);
        self.root
            .stage(Path::new(name), text.as_bytes(), 0o644)
            .unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        for name in [CASE, EXPECTED] {
            remove(&self.root, name);
        }
    }
}

/// The world of an edit that no witness has to touch.
struct Untouched;

impl World for Untouched {
    fn ask(&mut self, _: &str) -> Result<Reply, String> {
        unreachable!("no model is asked")
    }

    fn write(&mut self, _: &[Changed]) -> Result<(), String> {
        unreachable!("nothing is written")
    }

    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        unreachable!("nothing is restored")
    }

    fn check(&mut self, _: &mut Vec<String>) -> Outcome {
        unreachable!("the checks are started directly")
    }

    fn cancelled(&mut self) -> bool {
        unreachable!("no run asks")
    }
}

/// Runs the checks, after an edit of the named files when there are any.
fn run(
    analyzer: &Analyzer,
    project: &Project,
    items: &[String],
    files: Option<&[&str]>,
) -> (Outcome, Vec<String>) {
    let (profile, folders) = (profile(items), [analyzer.folder(), runner().1]);
    let (path, host) = (&project.folder.path, Isolation::Host);
    let (cancel, mut ran) = (AtomicBool::new(false), Vec::new());
    let dirs = Dirs {
        locks: analyzer.locks(),
        programs: &folders,
    };
    let outcome = match files {
        None => checks(&profile, path, &host, dirs, &cancel, &mut ran),
        Some(files) => {
            let changed: Vec<Changed> = files
                .iter()
                .map(|file| Changed {
                    path: (*file).to_owned(),
                    old: String::new(),
                    new: String::new(),
                    changes: Vec::new(),
                })
                .collect();
            let mut world = Untouched;
            let edit = Edit {
                files: &changed,
                world: &mut world,
            };
            let edit = Some(edit);
            edited(&profile, path, &host, dirs, &cancel, &mut ran, edit)
        }
    };
    (outcome, ran)
}

fn passed((outcome, ran): (Outcome, Vec<String>)) {
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert_eq!(ran, ["lint"]);
}

/// The output of a check that finished with a failure.
fn failed(outcome: Outcome) -> String {
    match outcome {
        Outcome::Failed {
            output,
            finished: true,
            ..
        } => output,
        other => panic!("{other:?}"),
    }
}

const DOCUMENT: &str = "a #%.bsl";
const SOURCE: &str = "Первая\r\nОшибка\n";

/// Read exactly one byte-counted request or notification from the client.
fn receive(input: &mut impl BufRead, method: &str, id: Option<u8>) -> std::io::Result<String> {
    std::fs::write(CASE, format!("waiting for {method}"))?;
    let mut header = String::new();
    input.read_line(&mut header)?;
    let size = header
        .strip_prefix("Content-Length: ")
        .and_then(|s| s.strip_suffix("\r\n"))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=65536).contains(n))
        .ok_or_else(|| std::io::Error::other("invalid request length"))?;
    let mut separator = [0; 2];
    input.read_exact(&mut separator)?;
    assert_eq!(&separator, b"\r\n");
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes)?;
    let body = String::from_utf8(bytes).unwrap();
    std::fs::write(CASE, format!("checking {method}: {body}"))?;
    assert!(body.contains(r#""jsonrpc":"2.0""#), "{body}");
    assert!(body.contains(&format!(r#""method":"{method}""#)), "{body}");
    match id {
        Some(id) => {
            let rest = body.split_once(r#""id":"#).unwrap().1;
            assert_eq!(rest.split([',', '}']).next().unwrap(), id.to_string());
        }
        None => assert!(!body.contains(r#""id":"#), "{body}"),
    }
    Ok(body)
}

fn reply(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n", bytes.len())?;
    out.write_all(bytes)?;
    out.flush()
}

/// Only the runner staged as the explicitly named server handles this dialogue.
fn serve_pull(case: &str) -> std::io::Result<()> {
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    let init = receive(&mut input, "initialize", Some(1))?;
    assert!(init.contains(r#""textDocument":{"diagnostic":{}"#));
    if case == "unsupported" {
        return reply(
            &mut out,
            br#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{}}}"#,
        );
    }
    reply(&mut out, br#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"diagnosticProvider":{"interFileDependencies":false,"workspaceDiagnostics":false}}}}"#)?;
    receive(&mut input, "initialized", None)?;
    let open = receive(&mut input, "textDocument/didOpen", None)?;
    assert!(open.contains(r#""languageId":"bsl""#));
    assert!(open.contains(r#""version":1"#));
    assert!(open.contains(r#""text":"Первая\r\nОшибка\n""#));
    let uri = open
        .split_once(r#""uri":""#)
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    assert!(
        uri.starts_with("file:///") && uri.ends_with("/a%20%23%25.bsl"),
        "{uri}"
    );
    let request = receive(&mut input, "textDocument/diagnostic", Some(2))?;
    assert!(request.contains(&format!(r#""textDocument":{{"uri":"{uri}"}}"#)));
    let response = match case {
        "clean" | "changed" => r#"{"jsonrpc":"2.0","id":2,"result":{"kind":"full","items":[]}}"#,
        "error" => {
            r#"{"jsonrpc":"2.0","id":2,"result":{"kind":"full","items":[{"range":{"start":{"line":1,"character":0},"end":{"line":1,"character":6}},"severity":1,"message":"Ошибка разбора"}]}}"#
        }
        "wrong-id" => r#"{"jsonrpc":"2.0","id":3,"result":{"kind":"full","items":[]}}"#,
        "unchanged" => r#"{"jsonrpc":"2.0","id":2,"result":{"kind":"unchanged","resultId":"old"}}"#,
        "absent" => r#"{"jsonrpc":"2.0","id":2,"result":{"kind":"full"}}"#,
        "bad-range" => {
            r#"{"jsonrpc":"2.0","id":2,"result":{"kind":"full","items":[{"range":{"start":{"line":1,"character":5},"end":{"line":1,"character":1}},"severity":2,"message":"bad"}]}}"#
        }
        "edit" => r#"{"jsonrpc":"2.0","id":2,"method":"workspace/applyEdit","params":{"edit":{}}}"#,
        "command" => {
            r#"{"jsonrpc":"2.0","id":2,"method":"workspace/executeCommand","params":{"command":"no"}}"#
        }
        "utf8" => return reply(&mut out, &[0xff]),
        "duplicate" => {
            out.write_all(b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}")?;
            return out.flush();
        }
        _ => return Err(std::io::Error::other("unknown pull fixture")),
    };
    if case == "changed" {
        std::fs::write(DOCUMENT, "changed")?;
    }
    reply(&mut out, response.as_bytes())?;
    if matches!(case, "clean" | "error" | "changed") {
        receive(&mut input, "shutdown", Some(3))?;
        reply(&mut out, br#"{"jsonrpc":"2.0","id":3,"result":null}"#)?;
        receive(&mut input, "exit", None)?;
    }
    Ok(())
}

fn pull_verdict(analyzer: &Analyzer, project: &Project) {
    let executable = analyzer.folder().join(file_name());
    project.put(DOCUMENT, SOURCE);
    project.put(CASE, "fixture not entered");
    let pull = |case: &str| {
        zodchi_community::lint::pull(
            &project.root,
            &executable,
            &[
                "analyze".to_owned(),
                "--fixture-pull".to_owned(),
                case.to_owned(),
            ],
            DOCUMENT,
            "bsl",
            std::time::Duration::from_secs(15),
            &AtomicBool::new(false),
        )
    };
    let clean = pull("clean").unwrap_or_else(|reason| {
        let stage = std::fs::read_to_string(project.folder.path.join(CASE)).unwrap_or_default();
        panic!("clean pull: {reason}; last fixture stage: {stage}")
    });
    assert!(clean.is_empty());
    let found = pull("error").unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].code, "LSP");
    assert_eq!(found[0].path, DOCUMENT);
    assert_eq!(found[0].line, 2);
    assert_eq!(found[0].message, "Ошибка разбора");
    assert_eq!(
        zodchi_community::lint::report(&found),
        "a #%.bsl:2 Ошибка разбора"
    );
    for (case, reason) in [
        ("unsupported", "server does not support pull diagnostics"),
        ("wrong-id", "unexpected JSON-RPC response"),
        ("unchanged", "invalid or stale document diagnostic report"),
        ("absent", "invalid or stale document diagnostic report"),
        ("bad-range", "invalid or stale document diagnostic report"),
        ("utf8", "invalid LSP frame"),
        ("duplicate", "invalid LSP frame"),
        ("edit", "unexpected JSON-RPC response"),
        ("command", "unexpected JSON-RPC response"),
        ("changed", "stale or cancelled diagnostics"),
    ] {
        assert_eq!(pull(case).unwrap_err(), reason, "{case}");
    }
    remove(&project.root, DOCUMENT);
}

fn verdict() {
    let (analyzer, project) = (Analyzer::new(), Project::new());
    let judged = |case: &str| {
        project.put(CASE, case);
        run(&analyzer, &project, &[Analyzer::command()], None)
    };
    passed(judged("style"));
    let both = failed(judged("faults").0);
    assert_eq!(both, "sub/a.bsl:1 bad line\nsub/a.bsl:11 declared twice");
    let many = failed(judged("many").0);
    assert_eq!(many.lines().count(), 20, "{many}");
    assert!(many.starts_with("a.bsl:1 broken\n"), "{many}");
    assert!(many.ends_with("\na.bsl:20 broken"), "{many}");
    assert_eq!(failed(judged("large").0), "a.bsl:3 broken");
    for (case, reason) in [
        ("utf8", "not UTF-8"),
        ("json", "is not JSON"),
        ("cut", "no done event"),
        ("zero", "analyzed no file"),
        ("failed", "could not analyze every file"),
        ("code", "exit code 0"),
        ("huge", "larger than 16 MiB"),
    ] {
        let (outcome, ran) = judged(case);
        match outcome {
            Outcome::Unstarted(said) => assert!(said.contains(reason), "{case}: {said}"),
            other => panic!("{case}: {other:?}"),
        }
        assert!(ran.is_empty(), "{case}: {ran:?}");
    }
    // Paths as Windows names them, on every platform.
    let file = r#"{"type":"file","path":"\\\\?\\E:\\dir\\src\\a.bsl","diagnostics":[{"code":"ParseError","message":"broken","start_line":0}]}"#;
    let report = [START, file, &done(1, 0)].join("\n");
    let found = faults(true, report.as_bytes(), r"E:\Dir", &[]).unwrap();
    assert_eq!((found[0].path.as_str(), found[0].line), ("src/a.bsl", 1));
    pull_verdict(&analyzer, &project);
}

fn scope() {
    let (analyzer, project) = (Analyzer::new(), Project::new());
    let lint = [Analyzer::command()];
    let after = |case: &str, expected: &str, files: Option<&[&str]>| {
        project.put(CASE, case);
        project.put(EXPECTED, expected);
        run(&analyzer, &project, &lint, files)
    };
    let changed = "--incremental\n--changed-files\na.bsl,src/b.OS";
    let files: &[&str] = &["a.bsl", "notes.txt", "src/b.OS"];
    passed(after("style", changed, Some(files)));
    passed(after("style", "", Some(&["a,b.bsl", "c.bsl"])));
    passed(after("style", "", None));
    // A start would be refused, so the pass proves that there was none.
    let (outcome, ran) = after("code", "no start", Some(&["notes.txt"]));
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert!(ran.is_empty(), "the analyzer never started");
    // An ordinary check of the same edit still starts and fails.
    let (name, _) = runner();
    let loud = check("loud", &[&name, "--child", "loud"], 60_000, &[]);
    let items = [Analyzer::command(), loud];
    let (outcome, ran) = run(&analyzer, &project, &items, Some(&["notes.txt"]));
    assert!(failed(outcome).contains("err-end"));
    assert!(ran.is_empty(), "neither check ran successfully");
}

/// A further code counts only for the check whose profile names it.
fn codes() {
    let (analyzer, project) = (Analyzer::new(), Project::new());
    let plain = Analyzer::command();
    let extend = |check: &str, codes: &str| {
        let open = check.strip_suffix('}').unwrap();
        format!(r#"{open},"codes":{codes}}}"#)
    };
    let more = extend(&plain, r#"["UnresolvedBareCall"]"#);
    project.put("a.bsl", "!method\n!bare\n");
    passed(run(&analyzer, &project, std::slice::from_ref(&plain), None));
    let found = failed(run(&analyzer, &project, std::slice::from_ref(&more), None).0);
    assert_eq!(found, "a.bsl:2 UnresolvedBareCall");
    project.put("a.bsl", "!parse\n");
    let found = failed(run(&analyzer, &project, std::slice::from_ref(&more), None).0);
    assert_eq!(found, "a.bsl:1 ParseError");
    remove(&project.root, "a.bsl");

    let read = |check: &str| {
        let text =
            format!(r#"{{"version":1,"name":"host","files":["src/lib.rs"],"checks":[{check}]}}"#);
        zodchi_profile::Profile::parse(&text)
    };
    assert!(read(&more).is_ok());
    for wrong in [
        "[]",
        "null",
        r#"["ParseError"]"#,
        r#"["UnresolvedMethodCall"]"#,
        r#"["UnresolvedBareCall","UnresolvedBareCall"]"#,
    ] {
        assert!(read(&extend(&plain, wrong)).is_err(), "{wrong}");
    }
    let (name, _) = runner();
    let other = check("other", &[&name, "--child", "eof"], 60_000, &[]);
    let other = extend(&other, r#"["UnresolvedBareCall"]"#);
    let (outcome, ran) = run(&analyzer, &project, &[other], None);
    assert!(
        matches!(&outcome, Outcome::Unstarted(said) if said.contains("codes")),
        "{outcome:?}"
    );
    assert!(ran.is_empty());
}

/// The application behind the launcher is started when it is there, by the home folder or by
/// the variable, and is a word of the installed one only.
fn application_first() {
    let (analyzer, project) = (Analyzer::new(), Project::new());
    analyzer.behind();
    project.put(CASE, "style");
    passed(run(&analyzer, &project, &[Analyzer::command()], None));
    let given = ["analyze", "jsonl"].map(str::to_owned);
    assert_eq!(
        application("bsl-analyzer", &given),
        Some("bsl-analyzer-app")
    );
    assert_eq!(application("tools/bsl-analyzer", &given), None);
    assert_eq!(application("bsl-analyzer", &given[..1]), None);

    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let folder = analyzer.folder();
    let last = |variables: &[&str]| {
        let pair = |name: &&str| ((*name).into(), folder.clone().into_os_string());
        let process = Process {
            variables: variables.iter().map(pair).collect(),
            program: PathBuf::new(),
            temporary: PathBuf::new(),
        };
        process.programs().pop()
    };
    let usual = folder.join(".bsl-analyzer").join("bin");
    assert_eq!(last(&[home, "PATH"]), Some(usual));
    assert_eq!(last(&[home, "BSL_ANALYZER_HOME"]), Some(folder.join("bin")));
    assert_eq!(last(&[]), None);
}

/// The file is ready before the witness, replaced when it differs and needed for a start;
/// a check with a configuration of its own gets no other.
fn config() {
    let (analyzer, project) = (Analyzer::new(), Project::new());
    let (locks, file) = (analyzer.locks(), Path::new(CONFIG));
    let lint = [Analyzer::command()];
    let stale = b"[platform_help]\nsource = \"auto\"\n";
    locks.stage(file, stale, 0o644).unwrap();
    // The witness is refused, so only the readiness can have replaced the file.
    let (wanted, folders) = (profile(&lint), [analyzer.folder()]);
    let client = Isolation::Client(std::env::current_exe().unwrap());
    let dirs = Dirs {
        locks,
        programs: &folders,
    };
    let (path, cancel) = (&project.folder.path, AtomicBool::new(false));
    let witness = (Path::new("relative"), &[][..]);
    let refused = ready(&wanted, path, &client, dirs, witness, &cancel);
    let reason = refused.unwrap_err();
    assert!(reason.contains("not an absolute program"), "{reason}");
    let mut held = Vec::new();
    locks.read(file, 100, &mut held).unwrap();
    assert_eq!(held, SETTINGS.as_bytes());
    project.put(CASE, "style");
    passed(run(&analyzer, &project, &lint, None));
    for own in [&["-c", OWN][..], &["--config", OWN], &[OWN_JOINED]] {
        let argv = [&["bsl-analyzer"][..], &COMMAND, own].concat();
        let items = [check("lint", &argv, 60_000, &[])];
        project.put(EXPECTED, &own.join("\n"));
        passed(run(&analyzer, &project, &items, None));
    }
    // A folder stands in the place of the file: no check starts, not even an earlier one.
    remove(locks, CONFIG);
    locks.make_folder(file).unwrap();
    let (name, _) = runner();
    let first = check("first", &[&name, "--child", "eof"], 60_000, &[]);
    let items = [first, Analyzer::command()];
    let (outcome, ran) = run(&analyzer, &project, &items, None);
    locks.remove_folder(file).unwrap();
    let Outcome::Unstarted(reason) = outcome else {
        panic!("{outcome:?}");
    };
    let said = "check lint: the configuration file of bsl-analyzer is not ready: ";
    assert!(reason.starts_with(said), "{reason}");
    assert!(ran.is_empty(), "{ran:?}");
}
