use crate::Case;
use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use zodchi_community::edits::Changed;
use zodchi_community::host::{
    checks, decide, edited, isolation, line, marks, probe, program, ready, secrets, Dirs, Edit,
    Isolation, Probe,
};
use zodchi_community::run::{Outcome, Reply, World};
use zodchi_disk::Root;
use zodchi_profile::Profile;

pub const CASES: &[Case] = &[
    ("community-host-path", path),
    ("community-host-isolation", sandbox),
    ("community-host-line", arguments),
    ("community-host-order", order),
    ("community-host-failure", failure),
    ("community-host-foreign", foreign),
    ("community-host-unstarted", unstarted),
    ("community-host-timeout", timeout),
];

/// A folder of its own in the temporary folder, removed once it is empty again.
pub(crate) struct Folder {
    pub(crate) parent: Root,
    name: String,
    pub(crate) path: PathBuf,
}

impl Folder {
    pub(crate) fn new() -> Folder {
        let parent = zodchi_disk::open_fleeting(&std::env::temp_dir()).unwrap();
        let name = format!("zodchi-host-{:016x}", RandomState::new().hash_one(0_u8));
        parent.make_folder(Path::new(&name)).unwrap();
        let path = parent.path().join(&name);
        Folder { parent, name, path }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.parent
            .remove_folder(Path::new(&self.name))
            .unwrap_or(());
    }
}

/// The runner itself: its file name and the folder that holds it.
pub(crate) fn runner() -> (String, PathBuf) {
    let path = std::env::current_exe().unwrap();
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    (name, path.parent().unwrap().to_path_buf())
}

pub(crate) fn check(name: &str, argv: &[&str], timeout_ms: u64, needs: &[&str]) -> String {
    let needs = if needs.is_empty() {
        String::new()
    } else {
        format!(r#","needs":{needs:?}"#)
    };
    format!(r#"{{"name":{name:?},"argv":{argv:?},"timeoutMs":{timeout_ms}{needs}}}"#)
}

pub(crate) fn profile(items: &[String]) -> Profile {
    let list = items.join(",");
    let text = format!(r#"{{"version":1,"name":"host","files":["src/lib.rs"],"checks":[{list}]}}"#);
    let Ok(profile) = Profile::parse(&text) else {
        panic!("profile refused: {text}");
    };
    profile
}

/// Runs the checks in an empty project as if the host already kept them in its sandbox.
fn run(items: &[String], cancelled: bool) -> (Outcome, Vec<String>) {
    let project = Folder::new();
    let folders = [runner().1];
    let cancel = AtomicBool::new(cancelled);
    let mut ran = Vec::new();
    let outcome = checks(
        &profile(items),
        &project.path,
        &Isolation::Host,
        Dirs {
            locks: &project.parent,
            programs: &folders,
        },
        &cancel,
        &mut ran,
    );
    (outcome, ran)
}

fn path() {
    let (name, folder) = runner();
    let project = Folder::new();
    let root = zodchi_disk::open_fleeting(&project.path).unwrap();
    let _planted = root
        .temporary(Path::new(&name), b"not a program", 0o755)
        .unwrap();
    let folders = [project.path.clone(), folder.clone()];
    let found = program(&name, &project.path, &folders);
    assert_eq!(found, Ok(folder.join(&name)));
    assert!(program(&name, &project.path, &folders[..1]).is_err());
    let inside = project.path.join(&name);
    assert!(program(inside.to_str().unwrap(), &project.path, &folders).is_err());
    assert!(program(&format!("./{name}"), &project.path, &folders).is_err());
    let items = [check("pass", &[&name, "--child", "eof"], 60_000, &[])];
    let (cancel, mut ran) = (AtomicBool::new(false), Vec::new());
    let outcome = checks(
        &profile(&items),
        &project.path,
        &Isolation::Host,
        Dirs {
            locks: &project.parent,
            programs: &folders,
        },
        &cancel,
        &mut ran,
    );
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert_eq!(ran, ["pass"]);
}

fn sandbox() {
    let home = Folder::new();
    let client = std::env::current_exe().unwrap();
    let chosen = Isolation::Client(client.clone());
    let plain = || ["PATH", "HOME"].map(OsString::from);
    let marked = || ["PATH", "CODEX_SANDBOX"].map(OsString::from);
    assert_eq!(probe(&home.path), Probe::Written);
    // The variable alone proves nothing while the home folder is writable.
    assert_eq!(isolation(&home.path, None, marked()), Ok(Isolation::None));
    let bare = isolation(&home.path, None, plain());
    assert_eq!(bare, Ok(Isolation::None));
    let written = isolation(&home.path, Some(client.clone()), marked());
    assert_eq!(written, Ok(chosen.clone()));
    let written = isolation(&home.path, Some(client.clone()), plain());
    assert_eq!(written, Ok(chosen.clone()));
    unsandboxed(&home, &bare.unwrap());
    let left = home.parent.list(Path::new(&home.name), 8).unwrap();
    assert!(left.is_empty(), "{left:?}");
    let host = decide(Probe::Denied, None, marked());
    assert_eq!(host, Ok(Isolation::Host));
    let host = decide(Probe::Denied, Some(client.clone()), marked());
    assert_eq!(host, Ok(Isolation::Host));
    // A denied write alone proves nothing either.
    let denied = decide(Probe::Denied, Some(client.clone()), plain());
    assert_eq!(denied, Ok(chosen));
    assert_eq!(decide(Probe::Denied, None, plain()), Ok(Isolation::None));
    let data = |value: &str| marks(&[("LocalAppData".into(), value.into())]);
    let private = data(r"C:\Users\a\AppData\Local\Packages\sandbox.{b05d}\AC");
    let expected = if cfg!(windows) {
        Isolation::Host
    } else {
        Isolation::None
    };
    assert_eq!(decide(Probe::Denied, None, private), Ok(expected));
    let public = data(r"C:\Users\a\AppData\Local");
    assert_eq!(decide(Probe::Denied, None, public), Ok(Isolation::None));
    let fault = Probe::Faulty("disk fault".to_owned());
    assert!(decide(fault.clone(), Some(client.clone()), marked()).is_err());
    assert!(decide(fault, None, plain()).is_err());
    // A missing home is a fault of its own kind, never a sign of a sandbox.
    let missing = home.path.join("missing");
    assert!(isolation(&missing, Some(client), marked()).is_err());
    assert!(isolation(&missing, None, plain()).is_err());
}

/// Without a sandbox no witness is asked for, and a check really runs the runner.
fn unsandboxed(home: &Folder, isolation: &Isolation) {
    let (name, folder) = runner();
    let (project, folders) = (&home.path, [folder]);
    let dirs = Dirs {
        locks: &home.parent,
        programs: &folders,
    };
    let wanted = profile(&[check("pass", &[&name, "--child", "eof"], 60_000, &[])]);
    let (cancel, mut ran) = (AtomicBool::new(false), Vec::new());
    let witness = Path::new("no-witness");
    let proven = ready(&wanted, project, isolation, dirs, (witness, &[]), &cancel);
    assert_eq!(proven, Ok(()));
    let outcome = checks(&wanted, project, isolation, dirs, &cancel, &mut ran);
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert_eq!(ran, ["pass"]);
}

fn arguments() {
    let program = std::env::current_exe().unwrap();
    let codex = program.with_file_name("client");
    let given = ["-c".to_owned(), "a b".to_owned()];
    let host = line(&Isolation::Host, &program, &given);
    assert_eq!(host, Ok((program.clone(), given.to_vec())));
    let bare = line(&Isolation::None, &program, &given);
    assert_eq!(bare, Ok((program.clone(), given.to_vec())));
    let (start, sandboxed) = line(&Isolation::Client(codex.clone()), &program, &given).unwrap();
    assert_eq!(start, codex);
    let at = sandboxed.iter().position(|part| part == "--").unwrap();
    let expected = ["--", program.to_str().unwrap(), "-c", "a b"];
    assert_eq!(sandboxed[at..], expected);
    let names = [
        "My_Token",
        "client_SECRET",
        "Db_PassWord",
        "x_Api_Key",
        "aws_Credential_file",
        "PATH",
    ]
    .map(OsString::from);
    assert_eq!(secrets(names.clone()), names[..5]);
}

fn order() {
    let (name, _) = runner();
    let argv = [name.as_str(), "--child", "eof"];
    let items = [
        check("base", &argv, 60_000, &[]),
        check("left", &argv, 60_000, &["base"]),
        check("right", &argv, 60_000, &["base"]),
    ];
    let (outcome, ran) = run(&items, false);
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert_eq!(ran, ["base", "left", "right"]);
    let (outcome, ran) = run(&items, true);
    assert!(matches!(outcome, Outcome::Unstarted(_)), "{outcome:?}");
    assert!(ran.is_empty());
    rust_checks(false);
}

fn failure() {
    let (name, _) = runner();
    // The child prints 3000 letters and a marker to each stream, non-ASCII on the second,
    // and ends with code 3: a profile takes no argument long enough to be repeated instead.
    let items = [
        check("first", &[&name, "--child", "loud"], 60_000, &[]),
        check("second", &[&name, "--child", "eof"], 60_000, &[]),
    ];
    let (outcome, ran) = run(&items, false);
    let printed = format!(
        "{}out-end\n{}err-end\n",
        "a".repeat(3_000),
        "é".repeat(3_000)
    );
    let skipped = printed.chars().count() - 4_000;
    let expected: String = printed.chars().skip(skipped).collect();
    let Outcome::Failed {
        name,
        output,
        finished,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(finished);
    assert_eq!(name, "first");
    assert_eq!(output, expected);
    assert!(output.contains("out-end\n"));
    assert!(output.ends_with("err-end\n"));
    assert!(ran.is_empty());
    rust_checks(true);
}

/// `Ошибка: нет файла` in the code page 1251, which Python writes on a Russian Windows.
pub(crate) const LEGACY: &[u8] = b"\xce\xf8\xe8\xe1\xea\xe0: \xed\xe5\xf2 \xf4\xe0\xe9\xeb\xe0\r\n";

/// Each stream is read by itself: UTF-8 stays, a code page of Windows is recognized there.
fn foreign() {
    let (name, _) = runner();
    let items = [check("first", &[&name, "--child", "foreign"], 60_000, &[])];
    let (outcome, _) = run(&items, false);
    let Outcome::Failed { output, .. } = outcome else {
        panic!("{outcome:?}");
    };
    let read = zodchi_proc::local_text(LEGACY);
    assert_eq!(read.is_some(), cfg!(windows));
    let read = read.unwrap_or_else(|| String::from_utf8_lossy(LEGACY).into_owned());
    assert_eq!(output, format!("Ошибка\n{read}"));
    #[cfg(windows)]
    code_pages();
}

/// The pages of a Russian Windows, whatever the system of the scenarios has.
#[cfg(windows)]
fn code_pages() {
    let russian = |bytes: &[u8]| zodchi_proc::text_in(bytes, [1251, 866]).unwrap();
    let text = "Ошибка: нет файла\r\n";
    assert_eq!(russian(LEGACY), text);
    let oem = b"\x8e\xe8\xa8\xa1\xaa\xa0: \xad\xa5\xe2 \xe4\xa0\xa9\xab\xa0\r\n";
    assert_eq!(russian(oem), text);
    // Capitals alone, and a word too short to tell more than its page.
    assert_eq!(russian(b"\xce\xd8\xc8\xc1\xca\xc0"), "ОШИБКА");
    assert_eq!(russian(b"\x8e\x98\x88\x81\x8a\x80"), "ОШИБКА");
    assert_eq!(russian(b"\xa4\xa0"), "да");
    assert_eq!(russian(b"\xe4\xe0"), "да");
    assert_eq!(zodchi_proc::text_in(b"", [1251, 866]), None);
    assert_eq!(zodchi_proc::text_in(b"x", [65_535, 65_534]), None);
    let western = zodchi_proc::text_in(b"d\xe9j\xe0 vu", [1252, 850]);
    assert_eq!(western.as_deref(), Some("déjà vu"));
}

/// The host must not restore and rerun Rust diagnostics as a BSL comparison.
struct Written;

impl World for Written {
    fn ask(&mut self, _: &str) -> Result<Reply, String> {
        unreachable!()
    }
    fn write(&mut self, _: &[Changed]) -> Result<(), String> {
        unreachable!()
    }
    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        unreachable!()
    }
    fn check(&mut self, _: &mut Vec<String>) -> Outcome {
        unreachable!()
    }
    fn cancelled(&mut self) -> bool {
        false
    }
}

/// A standalone, standard-library-only server. Its trace also records ordinary invocations.
const SERVER: &str = r###"
use std::io::{BufRead, Read, Write};
fn trace(s: &str) {
    let mut log = std::fs::OpenOptions::new().create(true).append(true).open("trace").unwrap();
    writeln!(log, "{s}").unwrap();
}
fn read(method: &str) -> String {
    let mut input = std::io::stdin().lock();
    let mut header = String::new();
    input.read_line(&mut header).unwrap();
    let n = header.strip_prefix("Content-Length: ").unwrap().strip_suffix("\r\n").unwrap();
    let mut body = vec![0; n.parse().unwrap()];
    let mut blank = String::new();
    input.read_line(&mut blank).unwrap();
    assert_eq!(blank, "\r\n");
    input.read_exact(&mut body).unwrap();
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains(r#""jsonrpc":"2.0""#));
    assert!(text.contains(&format!(r#""method":"{method}""#)));
    text
}
fn send(body: &str) {
    print!("Content-Length: {}\r\n\r\n{body}", body.len());
    std::io::stdout().flush().unwrap();
}
fn main() {
    if let Some(arg) = std::env::args().nth(1) { trace(&arg); return; }
    assert!(read("initialize").contains(r#""id":1"#));
    send(r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"diagnosticProvider":{}}}}"#);
    read("initialized");
    let open = read("textDocument/didOpen");
    assert!(open.contains(r#""languageId":"rust""#));
    assert!(open.contains(r#""version":1"#));
    let name = if open.contains("first.rs\"") { "first.rs" } else { "second file.rs" };
    let path = std::env::current_dir().unwrap().join(name);
    let raw = path.to_str().unwrap().replace('\\', "/");
    let raw = raw.strip_prefix("//?/").unwrap_or(&raw);
    let mut uri = String::from(if raw.starts_with('/') { "file://" } else { "file:///" });
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || b"/:-._~".contains(&b) { uri.push(b as char); }
        else { uri.push_str(&format!("%{b:02X}")); }
    }
    let field = format!(r#""uri":"{uri}""#);
    assert!(open.contains(&field));
    let text = std::fs::read_to_string(name).unwrap();
    assert!(open.contains(&format!(r#""text":"{}""#, text.replace('\n', "\\n"))));
    let pull = read("textDocument/diagnostic");
    assert!(pull.contains(&field) && pull.contains(r#""id":2"#));
    trace(name);
    if text.ends_with("stall") { std::thread::sleep(std::time::Duration::from_secs(30)); }
    if text.ends_with("workspace") {
        send(r#"{"jsonrpc":"2.0","id":7,"method":"workspace/applyEdit","params":{"edit":{"documentChanges":[{"kind":"delete","uri":"URI"}]}}}"#.replace("URI", &uri).as_str());
        if std::io::stdin().read(&mut [0]).unwrap_or(0) > 0 { trace("workspace reply"); }
        return;
    }
    let item = r#"{"severity":2,"message":"problem","range":{"start":{"line":1,"character":0},"end":{"line":1,"character":1}}}"#;
    let items = if text.ends_with("error") { item.replacen(":2", ":1", 1) }
        else if name == "first.rs" { item.to_owned() } else { String::new() };
    send(&format!(r#"{{"jsonrpc":"2.0","id":2,"result":{{"kind":"full","items":[{items}]}}}}"#));
    assert!(read("shutdown").contains(r#""id":3"#));
    send(r#"{"jsonrpc":"2.0","id":3,"result":null}"#);
    read("exit");
}
"###;

fn rust_checks(failures: bool) {
    use std::fs;
    use std::process::Command;
    let tools = Folder::new();
    let exe = format!("rust-analyzer{}", std::env::consts::EXE_SUFFIX);
    fs::write(tools.path.join("server.rs"), SERVER).unwrap();
    assert!(Command::new("rustc")
        .current_dir(&tools.path)
        .args(["--edition=2021", "server.rs", "-o", &exe])
        .status()
        .unwrap()
        .success());
    let modes: &[&str] = if failures {
        &["error", "workspace", "stall", "cancel"]
    } else {
        &["clean", "idle", "none"]
    };
    for &mode in modes {
        let project = Folder::new();
        let root = &project.path;
        fs::write(root.join(&exe), b"not a server").unwrap();
        assert!(program("rust-analyzer", root, std::slice::from_ref(root)).is_err());
        let folders = [root.clone(), tools.path.clone()];
        let dirs = Dirs {
            locks: &project.parent,
            programs: &folders,
        };
        let limit = if mode == "stall" { 2_000 } else { 60_000 };
        let wanted = profile(&[
            check("before", &["rust-analyzer", "before"], 60_000, &[]),
            check("rust", &["rust-analyzer"], limit, &["before"]),
            check("after", &["rust-analyzer", "after"], 60_000, &["rust"]),
        ]);
        let changed = |path: &str, text: &str| Changed {
            path: path.to_owned(),
            old: "original".to_owned(),
            new: text.to_owned(),
            changes: Vec::new(),
        };
        fs::write(root.join("unchanged.rs"), "original").unwrap();
        fs::write(root.join("note.txt"), "edited").unwrap();
        let mut files = vec![changed("note.txt", "edited"), changed("deleted.rs", "")];
        let second = format!("// edited\n// {mode}");
        if !matches!(mode, "idle" | "none") {
            let first = changed("first.rs", "// edited\n// warning");
            fs::write(root.join(&first.path), &first.new).unwrap();
            fs::write(root.join("second file.rs"), &second).unwrap();
            files.extend([first.clone(), first, changed("second file.rs", &second)]);
        }
        let mut world = Written;
        let edit = (mode != "none").then_some(Edit {
            files: &files,
            world: &mut world,
        });
        let mut ran = Vec::new();
        let cancel = AtomicBool::new(mode == "cancel");
        let outcome = edited(
            &wanted,
            root,
            &Isolation::Host,
            dirs,
            &cancel,
            &mut ran,
            edit,
        );
        let trace = fs::read_to_string(root.join("trace")).unwrap_or_default();
        match mode {
            "clean" => {
                assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
                assert_eq!(ran, ["before", "rust", "after"]);
                assert_eq!(trace, "before\nfirst.rs\nsecond file.rs\nafter\n");
            }
            "idle" | "none" => {
                assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
                assert_eq!(ran, ["before", "after"]);
                assert_eq!(trace, "before\nafter\n");
            }
            "cancel" => {
                assert!(matches!(outcome, Outcome::Unstarted(_)), "{outcome:?}");
                assert!(ran.is_empty() && trace.is_empty());
            }
            _ => {
                assert_eq!(ran, ["before"]);
                assert_eq!(trace, "before\nfirst.rs\nsecond file.rs\n");
                assert_eq!(
                    fs::read_to_string(root.join("second file.rs")).unwrap(),
                    second
                );
                if mode == "error" {
                    assert!(
                        matches!(&outcome, Outcome::Failed { name, output, finished: true }
                        if name == "rust" && output == "second file.rs:2 problem"),
                        "{outcome:?}"
                    );
                } else {
                    assert!(
                        matches!(&outcome, Outcome::Unstarted(reason)
                        if reason.contains("second file.rs")),
                        "{outcome:?}"
                    );
                }
            }
        }
        for entry in fs::read_dir(root).unwrap() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
    }
    for entry in fs::read_dir(&tools.path).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
}

fn unstarted() {
    let (name, _) = runner();
    let items = [
        check("present", &[&name, "--child", "eof"], 60_000, &[]),
        check("absent", &["zodchi-no-such-program"], 60_000, &[]),
    ];
    let (outcome, ran) = run(&items, false);
    let Outcome::Unstarted(reason) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("check absent"), "{reason}");
    assert!(
        reason.contains("Install zodchi-no-such-program"),
        "{reason}"
    );
    assert!(ran.is_empty());
    // The reader already refuses a profile without checks, so none can reach a pass.
    for list in ["", r#","checks":[]"#] {
        let text = format!(r#"{{"version":1,"name":"host","files":["src/lib.rs"]{list}}}"#);
        assert!(Profile::parse(&text).is_err(), "{text}");
    }
}

fn timeout() {
    let (name, _) = runner();
    let items = [check("slow", &[&name, "--child", "stall"], 1_000, &[])];
    let (outcome, ran) = run(&items, false);
    let Outcome::Failed {
        name,
        output,
        finished,
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    assert!(!finished);
    assert_eq!(name, "slow");
    assert!(
        output.starts_with("The check exceeded its 1000 ms.\n"),
        "{output}"
    );
    assert!(ran.is_empty());
}
