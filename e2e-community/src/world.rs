use crate::host::{check, profile, runner, Folder};
use crate::lint::{Analyzer, EXPECTED};
use crate::Case;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::AtomicBool;
use zodchi_community::ask::prepare;
use zodchi_community::edits::Changed;
use zodchi_community::host::{ready, Dirs, Isolation};
use zodchi_community::run::{delegate, Limits, Outcome, Reply, Report, World};
use zodchi_community::world::{lock, recover, Model, Real};
use zodchi_disk::{open_fleeting, Root};
use zodchi_profile::Profile;

pub const CASES: &[Case] = &[
    ("community-world-pass", pass),
    ("community-world-rollback", rollback),
    ("community-world-stale", stale),
    ("community-world-conflict", conflict),
    ("community-world-lock", exclusive),
    ("community-world-killed", killed),
    ("community-world-undo-required", required),
    ("community-world-undo-displaced", displaced),
    ("community-world-undo-partial", partial),
    ("community-world-undo-invalid", invalid),
    ("community-world-undo-command", command),
    ("community-world-ready", witnessed),
    ("community-world-bsl-return", bsl_return),
    ("community-world-bsl-witness", bsl_witness),
];

const A: &str = "retry a\r\nkeep\r\n";
const B: &str = "retry b\nkeep";
const OTHER: &str = "retry other\n";
const NEW_A: &str = "fixed a\r\nkeep\r\n";
const NEW_B: &str = "fixed b\nkeep";
const ANSWER: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["fixed a"]},{"file":"b.txt","start":1,"end":1,"lines":["fixed b"]}]}"#;

/// A temporary folder with three files; all its files are removed before it is.
struct Site {
    root: Root,
    folder: Folder,
}

impl Site {
    fn new() -> Site {
        let folder = Folder::new();
        let root = open_fleeting(&folder.path).unwrap();
        let site = Site { root, folder };
        for (name, text) in [("a.txt", A), ("b.txt", B), ("other.txt", OTHER)] {
            site.put(name, text);
        }
        site
    }

    /// Writes a file as somebody outside the run would.
    fn put(&self, name: &str, text: &str) {
        remove(&self.root, name);
        let path = Path::new(name);
        self.root.stage(path, text.as_bytes(), 0o644).unwrap();
    }

    fn text(&self, name: &str) -> String {
        let mut bytes = Vec::new();
        let path = Path::new(name);
        self.root.read(path, 4_194_304, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    fn texts(&self) -> [String; 3] {
        ["a.txt", "b.txt", "other.txt"].map(|name| self.text(name))
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        for name in names(&self.folder.path) {
            remove(&self.root, &name);
        }
    }
}

fn remove(root: &Root, name: &str) {
    if let Ok(pin) = root.pin(Path::new(name)) {
        root.remove(pin).unwrap_or(());
    }
}

fn names(folder: &Path) -> Vec<String> {
    let parent = open_fleeting(folder.parent().unwrap()).unwrap();
    let inside = Path::new(folder.file_name().unwrap());
    let entries = parent.list(inside, 8).unwrap().into_iter();
    let mut names: Vec<String> = entries
        .map(|entry| entry.name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A real world over the site; its one check is the runner in the given child mode.
fn over<T>(site: &Site, mode: &str, act: impl FnOnce(&mut Real<'_>) -> T) -> T {
    let locks = Site::new();
    let done = over_in(&site.root, &locks.root, mode, act);
    assert!(
        notes(&locks.root).is_empty(),
        "a settled run leaves no note"
    );
    let mut back = Vec::new();
    recover(&site.root, &locks.root, &mut back).unwrap();
    assert!(back.is_empty(), "a settled run is not replayed");
    done
}

fn over_in<T>(root: &Root, locks: &Root, mode: &str, act: impl FnOnce(&mut Real<'_>) -> T) -> T {
    let (name, folder) = runner();
    let items = [check("test", &[&name, "--child", mode], 60_000, &[])];
    let (profile, folders) = (profile(&items), [folder]);
    let (host, cancel) = (Isolation::Host, AtomicBool::new(false));
    let model: Model<'_> = Box::new(|_| {
        Ok(Reply {
            text: ANSWER.to_owned(),
            input: 10,
            output: 5,
            cached: None,
            spent: Some(15),
        })
    });
    let dirs = Dirs {
        locks,
        programs: &folders,
    };
    let mut world = Real::new(root, &profile, &host, dirs, &cancel, model);
    act(&mut world)
}

fn delegated(site: &Site, mode: &str) -> Report {
    let prepared = prepare("retry", &[], &[("a.txt", A), ("b.txt", B)]).unwrap();
    over(site, mode, |world| {
        delegate(world, &prepared, Limits { attempts: 1 })
    })
}

fn change(path: &str, old: &str, new: &str) -> Changed {
    Changed {
        path: path.to_owned(),
        old: old.to_owned(),
        new: new.to_owned(),
        // The world reads only the texts.
        changes: Vec::new(),
    }
}

fn changes() -> [Changed; 2] {
    [change("a.txt", A, NEW_A), change("b.txt", B, NEW_B)]
}

/// A real world over the site with the analyzer and one ordinary check after it.
fn analyzed<T>(
    extra: bool,
    site: &Site,
    analyzer: &Analyzer,
    model: Model<'_>,
    act: impl FnOnce(&mut Real<'_>) -> T,
) -> T {
    let (name, folder) = runner();
    let after = check("after", &[&name, "--child", "eof"], 60_000, &[]);
    let mut lint = Analyzer::command();
    if extra {
        lint.insert_str(1, r#""codes":["UnresolvedBareCall"],"#);
    }
    let items = [lint, after];
    let (profile, folders) = (profile(&items), [analyzer.folder(), folder]);
    let (host, cancel) = (Isolation::Host, AtomicBool::new(false));
    let dirs = Dirs {
        locks: analyzer.locks(),
        programs: &folders,
    };
    let mut world = Real::new(&site.root, &profile, &host, dirs, &cancel, model);
    act(&mut world)
}

/// Hold a real write open until killed. EOF also releases the child if the parent dies.
pub(crate) fn interrupted(project: &str, locks: &str) -> io::Result<ExitCode> {
    let root = zodchi_disk::open(Path::new(project)).unwrap();
    let locks = zodchi_disk::open(Path::new(locks)).unwrap();
    let _guard = lock(&root, &locks).unwrap();
    over_in(&root, &locks, "eof", |world| {
        world.write(&changes()).unwrap();
        writeln!(io::stdout(), "written")?;
        io::stdout().flush()?;
        io::stdin().read_line(&mut String::new())?;
        Ok(ExitCode::FAILURE)
    })
}

fn killed() {
    let (site, locks) = (Site::new(), Site::new());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--child", "undo"])
        .arg(site.root.path())
        .arg(locks.root.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "written");
    let mut back = Vec::new();
    let busy = recover(&site.root, &locks.root, &mut back).unwrap_err();
    assert!(busy.reason.contains("another run"));
    assert!(back.is_empty());
    assert_eq!(site.texts(), [NEW_A, NEW_B, OTHER]);
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert_eq!(notes(&locks.root).len(), 1);
    recover(&site.root, &locks.root, &mut back).unwrap();
    assert_eq!(back, ["a.txt", "b.txt"]);
    assert_eq!(site.texts(), [A, B, OTHER]);
    assert!(notes(&locks.root).is_empty());
}

/// Drop before the result is known. The exact on-disk record must survive.
fn unchecked(site: &Site, locks: &Root) -> String {
    over_in(&site.root, locks, "eof", |world| {
        world.write(&changes()).unwrap()
    });
    let saved = notes(locks);
    assert_eq!(saved.len(), 1);
    saved[0].clone()
}

fn required() {
    let (site, locks) = (Site::new(), Site::new());
    let name = unchecked(&site, &locks.root);
    let mut back = Vec::new();
    recover(&site.root, &locks.root, &mut back).unwrap();
    assert_eq!(back, ["a.txt", "b.txt"]);
    // No permission assumptions: a folder in the way always prevents publication.
    let path = Path::new(&name);
    let before = names(&locks.folder.path);
    locks.root.make_folder(path).unwrap();
    let report = over_in(&site.root, &locks.root, "eof", |world| {
        zodchi_community::run::patch(world, changes().to_vec())
    });
    assert_eq!(report.failure.unwrap().place, "write");
    assert!(report.checks.is_empty());
    assert_eq!(site.texts(), [A, B, OTHER]);
    locks.root.remove_folder(path).unwrap();
    assert_eq!(
        names(&locks.folder.path),
        before,
        "no abandoned staging file"
    );
}

/// A directory handle still works after a rename. Its new files would be
/// invisible to the next run, even if another directory now has its old name.
fn displaced() {
    let (site, parent) = (Site::new(), Folder::new());
    let path = parent.path.join("store");
    let moved = parent.path.join("moved");
    std::fs::create_dir(&path).unwrap();
    let locks = zodchi_disk::open(&path).unwrap();
    std::fs::rename(&path, &moved).unwrap();
    for replacement in [false, true] {
        if replacement {
            std::fs::create_dir(&path).unwrap();
        }
        let report = over_in(&site.root, &locks, "eof", |world| {
            zodchi_community::run::patch(world, changes().to_vec())
        });
        let refusal = report.failure.expect("the store is no longer reachable");
        assert_eq!(refusal.place, "write");
        assert!(refusal.reason.contains("undo"), "{refusal:?}");
        assert!(report.checks.is_empty());
        assert_eq!(site.texts(), [A, B, OTHER]);
        assert!(names(&moved).is_empty());
    }
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&moved, &path).unwrap();
    let note = unchecked(&site, &locks);
    let saved = std::fs::read(path.join(&note)).unwrap();
    std::fs::rename(&path, &moved).unwrap();
    let mut back = Vec::new();
    let refusal = recover(&site.root, &locks, &mut back).unwrap_err();
    assert_eq!(refusal.place, "recovery");
    assert!(back.is_empty());
    assert_eq!(site.texts(), [NEW_A, NEW_B, OTHER]);
    assert_eq!(std::fs::read(moved.join(note)).unwrap(), saved);
    std::fs::rename(&moved, &path).unwrap();
    recover(&site.root, &locks, &mut back).unwrap();
    assert_eq!(back, ["a.txt", "b.txt"]);
    assert_eq!(site.texts(), [A, B, OTHER]);
    assert!(notes(&locks).is_empty());
    for name in names(&path) {
        remove(&locks, &name);
    }
    drop(locks);
    std::fs::remove_dir(path).unwrap();
}

fn partial() {
    let (site, locks) = (Site::new(), Site::new());
    let name = unchecked(&site, &locks.root);
    let saved = locks.text(&name);
    // The second file cannot be read. Restore the first, then retry the second
    // without writing over the already restored first file.
    remove(&site.root, "b.txt");
    let mut back = Vec::new();
    let refusal = recover(&site.root, &locks.root, &mut back).unwrap_err();
    assert!(refusal.reason.contains("b.txt"));
    assert_eq!(back, ["a.txt"]);
    assert_eq!(site.text("a.txt"), A);
    assert_eq!(locks.text(&name), saved);
    site.put("b.txt", NEW_B);
    back.clear();
    recover(&site.root, &locks.root, &mut back).unwrap();
    assert_eq!(back, ["b.txt"]);
    assert_eq!(site.texts(), [A, B, OTHER]);
    assert!(notes(&locks.root).is_empty());
    // The state after just the first swap: the second still holds its original.
    locks.put(&name, &saved);
    site.put("a.txt", NEW_A);
    back.clear();
    recover(&site.root, &locks.root, &mut back).unwrap();
    assert_eq!(back, ["a.txt"]);
    assert_eq!(site.texts(), [A, B, OTHER]);
    assert!(notes(&locks.root).is_empty());
}

fn invalid() {
    let (site, locks) = (Site::new(), Site::new());
    let name = unchecked(&site, &locks.root);
    let text = locks.text(&name);
    let (_, rest) = text.split_once(r#""at":"#).unwrap();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let old = text.replace(&digits, "1");
    let missing = text.replace(r#""old":"retry b"#, r#""other":"retry b"#);
    assert_ne!(missing, text);
    let duplicate = text.replace("b.txt", "a.txt");
    for note in [old.as_str(), "{", &missing, &duplicate] {
        locks.put(&name, note);
        let mut back = Vec::new();
        let failure = recover(&site.root, &locks.root, &mut back).unwrap_err();
        assert_eq!(failure.place, "recovery");
        assert!(back.is_empty());
        assert_eq!(site.texts(), [NEW_A, NEW_B, OTHER]);
        over_in(&site.root, &locks.root, "eof", |world| {
            let other = [change("other.txt", OTHER, "not allowed")];
            assert!(world.write(&other).unwrap_err().contains("undo"));
            world.restore(&other).unwrap();
        });
        assert_eq!(locks.text(&name), note);
        assert_eq!(site.texts(), [NEW_A, NEW_B, OTHER]);
    }
}

/// A conflict in the user-data journal stops the command before patch input.
fn command() {
    use zodchi_community::command::{start, Process};
    let (site, user, temp) = (Site::new(), Folder::new(), Folder::new());
    let data = if cfg!(target_os = "macos") {
        user.path
            .join("Library/Application Support/ZodchiCommunity")
    } else {
        user.path.join("ZodchiCommunity")
    };
    let locks = zodchi_community::world::open_folder(&data).unwrap();
    let name = unchecked(&site, &locks);
    site.put("b.txt", OTHER);
    let process = Process {
        variables: ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME"]
            .map(|key| (key.into(), user.path.clone().into_os_string()))
            .to_vec(),
        program: std::env::current_exe().unwrap(),
        temporary: temp.path.clone(),
    };
    let args = [
        "patch".into(),
        "--project".into(),
        site.root.path().as_os_str().to_owned(),
    ];
    let mut input = io::Cursor::new(b"not read");
    let (answer, code) = start(&args, &process, &mut input, &AtomicBool::new(false));
    assert_eq!(code, 1);
    assert_eq!(input.position(), 0);
    for part in [
        r#""place":"recovery""#,
        r#""state":"partly restored""#,
        r#""recovered":["a.txt"]"#,
        "b.txt",
        &name,
    ] {
        assert!(answer.contains(part), "{answer}");
    }
    assert_eq!(site.texts(), [A, OTHER, OTHER]);
    assert_eq!(notes(&locks), [name]);
    for entry in locks.list(Path::new(""), 10).unwrap() {
        remove(&locks, entry.name.to_str().unwrap());
    }
    drop(locks);
    std::fs::remove_dir(data).unwrap();
    if cfg!(target_os = "macos") {
        std::fs::remove_dir(user.path.join("Library/Application Support")).unwrap();
        std::fs::remove_dir(user.path.join("Library")).unwrap();
    }
}

fn notes(folder: &Root) -> Vec<String> {
    let entries = folder.list(Path::new(""), 1000).unwrap().into_iter();
    let names = entries.filter_map(|entry| entry.name.into_string().ok());
    names.filter(|name| name.ends_with(".undo")).collect()
}

/// A fault goes back to the model as its line, over the original text.
fn bsl_return() {
    let (site, analyzer) = (Site::new(), Analyzer::new());
    let original = "A = 1;\n";
    site.put("m.bsl", original);
    site.put(EXPECTED, "--incremental\n--changed-files\nm.bsl");
    let mut sent = Vec::new();
    let model: Model<'_> = Box::new(|text| {
        sent.push((text.to_owned(), site.text("m.bsl")));
        let line = if sent.len() == 1 {
            "A = !parse;"
        } else {
            "A = 2;"
        };
        let answer =
            format!(r#"{{"edits":[{{"file":"m.bsl","start":1,"end":1,"lines":["{line}"]}}]}}"#);
        Ok(Reply {
            text: answer,
            input: 10,
            output: 5,
            cached: None,
            spent: Some(15),
        })
    });
    let prepared = prepare("retry", &[], &[("m.bsl", original)]).unwrap();
    let report = analyzed(false, &site, &analyzer, model, |world| {
        delegate(world, &prepared, Limits { attempts: 2 })
    });
    assert_eq!(report.failure, None);
    assert_eq!(report.attempts, 2);
    assert_eq!(report.checks, ["lint", "after"]);
    assert_eq!(site.text("m.bsl"), "A = 2;\n");
    let (returned, held) = &sent[1];
    assert!(
        returned.contains("It failed at lint: m.bsl:1 ParseError\n"),
        "{returned}"
    );
    assert!(!returned.contains(r#""type""#), "{returned}");
    assert_eq!(held, original);
}

/// Writes the files over their old texts and checks them: the outcome, the checks that
/// passed and what the files hold then.
fn judged(
    analyzer: &Analyzer,
    files: &[(&str, &str, &str)],
) -> (Outcome, Vec<String>, Vec<String>) {
    judged_codes(analyzer, files, false)
}
fn judged_codes(
    analyzer: &Analyzer,
    files: &[(&str, &str, &str)],
    extra: bool,
) -> (Outcome, Vec<String>, Vec<String>) {
    let site = Site::new();
    let changed: Vec<Changed> = files
        .iter()
        .map(|&(path, old, new)| {
            site.put(path, old);
            change(path, old, new)
        })
        .collect();
    let model: Model<'_> = Box::new(|_| unreachable!("no model is asked"));
    analyzed(extra, &site, analyzer, model, |world| {
        world.write(&changed).unwrap();
        let mut ran = Vec::new();
        let outcome = world.check(&mut ran);
        let texts = files.iter().map(|file| site.text(file.0)).collect();
        if matches!(outcome, Outcome::Passed) {
            world.accept().unwrap();
        } else {
            world.restore(&changed).unwrap();
        }
        (outcome, ran, texts)
    })
}

/// Only more faults of a module and code than before fail an edit.
fn bsl_witness() {
    type Files<'a> = &'a [(&'a str, &'a str, &'a str)];
    let analyzer = Analyzer::new();
    // The files with their old and new texts, and the faults that fail the edit.
    let cases: [(Files<'_>, &str); 5] = [
        (
            &[("m.bsl", "!parse\nA\n", "B\n!parse\n"), ("a.txt", A, NEW_A)],
            "",
        ),
        (&[("m.bsl", "!parse\n!parse\n", "!parse\n")], ""),
        (
            &[("m.bsl", "!parse\n", "!parse\n!parse\n")],
            "m.bsl:1 ParseError\nm.bsl:2 ParseError",
        ),
        (&[("m.bsl", "!twice\n", "!parse\n")], "m.bsl:1 ParseError"),
        (
            &[("m.bsl", "!parse\n", "A\n"), ("n.bsl", "B\n", "!parse\n")],
            "n.bsl:1 ParseError",
        ),
    ];
    for (files, faults) in cases {
        let (outcome, ran, texts) = judged(&analyzer, files);
        let expected: Vec<&str> = if faults.is_empty() {
            assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
            assert_eq!(ran, ["lint", "after"]);
            files.iter().map(|file| file.2).collect()
        } else {
            match outcome {
                Outcome::Failed { output, .. } => assert_eq!(output, faults),
                other => panic!("{other:?}"),
            }
            assert!(ran.is_empty(), "{ran:?}");
            files.iter().map(|file| file.1).collect()
        };
        assert_eq!(texts, expected);
    }
    let added = [(
        "Тест.bsl",
        "A
",
        "A
!missing
",
    )];
    assert!(matches!(judged(&analyzer, &added).0, Outcome::Passed));
    // Opting into bare calls must not turn on unrelated method diagnostics.
    let method = [(
        "Тест.bsl",
        "A
",
        "A
!method
",
    )];
    assert!(matches!(
        judged_codes(&analyzer, &method, true).0,
        Outcome::Passed
    ));
    let (outcome, _, texts) = judged_codes(&analyzer, &added, true);
    assert!(
        matches!(outcome,Outcome::Failed {output,..} if output=="Тест.bsl:2 UnresolvedBareCall")
    );
    assert_eq!(
        texts,
        ["A
"]
    );
    assert!(matches!(
        judged_codes(
            &analyzer,
            &[(
                "m.bsl",
                "!missing
",
                "B
!missing
"
            )],
            true
        )
        .0,
        Outcome::Passed
    ));
    assert!(matches!(
        judged_codes(
            &analyzer,
            &[(
                "m.bsl", "A
", "!parse
"
            )],
            true
        )
        .0,
        Outcome::Failed { .. }
    ));
    // The report of this original text is over the limit, so it can be no witness.
    let many = "!twice\n".repeat(170_000);
    // A clean edit never asks for it.
    let (outcome, ran, texts) = judged(&analyzer, &[("m.bsl", &many, "A\n")]);
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");
    assert_eq!(ran, ["lint", "after"]);
    assert_eq!(texts, ["A\n"]);
    // A faulty edit cannot be judged: no pass and no edit stays.
    let (outcome, ran, texts) = judged(&analyzer, &[("m.bsl", &many, "!parse\n")]);
    match outcome {
        Outcome::Unstarted(reason) => {
            assert!(reason.contains("larger than 16 MiB"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert!(ran.is_empty(), "{ran:?}");
    assert!(texts[0] == many, "the original text is not back");
}

fn pass() {
    let site = Site::new();
    let mode = || site.root.stat(Path::new("a.txt")).unwrap().1.mode;
    let before = mode();
    let report = delegated(&site, "eof");
    assert_eq!(report.failure, None);
    assert_eq!(report.checks, ["test"]);
    assert_eq!(site.texts(), [NEW_A, NEW_B, OTHER]);
    assert_eq!(mode(), before);
    assert_eq!(names(&site.folder.path), ["a.txt", "b.txt", "other.txt"]);
}

fn rollback() {
    let site = Site::new();
    let report = delegated(&site, "loud");
    assert!(report.failure.is_some());
    assert!(report.checks.is_empty());
    assert_eq!(report.failed.as_deref(), Some("test"));
    assert_eq!(site.texts(), [A, B, OTHER]);

    let locks = Site::new();
    let (name, folder) = runner();
    let scoped = profile(&[format!(
        r#"{{"name":"scoped","argv":[{name:?},"--child","eof"],"timeoutMs":60000,"paths":["other.txt"]}}"#
    )]);
    let dirs = Dirs {
        locks: &locks.root,
        programs: &[folder],
    };
    let cancel = AtomicBool::new(false);
    let mut world = Real::new(
        &site.root,
        &scoped,
        &Isolation::Host,
        dirs,
        &cancel,
        Box::new(|_| unreachable!()),
    );
    let report = zodchi_community::run::patch(&mut world, changes().to_vec());
    assert!(report.failure.is_some());
    assert!(report.checks.is_empty());
    assert!(report.changed.is_empty());
    assert_eq!(site.texts(), [A, B, OTHER]);
    assert!(notes(&locks.root).is_empty());
}

fn stale() {
    let site = Site::new();
    over(&site, "eof", |world| {
        site.put("b.txt", "somebody\n");
        let reason = world.write(&changes()).unwrap_err();
        assert!(reason.contains("b.txt"), "{reason}");
        assert_eq!(world.restore(&changes()), Ok(()));
    });
    assert_eq!(site.texts(), [A, "somebody\n", OTHER]);
}

fn conflict() {
    let (site, locks) = (Site::new(), Site::new());
    over_in(&site.root, &locks.root, "eof", |world| {
        world.write(&changes()).unwrap();
        assert_eq!(world.residual().len(), 2);
        assert!(matches!(world.check(&mut Vec::new()), Outcome::Passed));
        site.put("a.txt", "somebody\n");
        assert!(world.accept().unwrap_err().contains("a.txt"));
        let reason = world.restore(&changes()).unwrap_err();
        assert!(reason.contains("a.txt"), "{reason}");
        assert!(!reason.contains("b.txt"), "{reason}");
        // Neither a restored file nor the text of somebody else is an edit that remains.
        assert!(world.residual().is_empty());
        assert!(
            world.restore(&changes()).is_err(),
            "reporting is not rollback"
        );
    });
    assert_eq!(site.texts(), ["somebody\n", B, OTHER]);
    let name = notes(&locks.root).pop().unwrap();
    let saved = locks.text(&name);
    assert!(saved.contains("retry a"));
    let reason = recover(&site.root, &locks.root, &mut Vec::new()).unwrap_err();
    assert!(reason.reason.contains("a.txt"));
    assert_eq!(site.texts(), ["somebody\n", B, OTHER]);
    assert_eq!(locks.text(&name), saved);
}

fn exclusive() {
    let (site, locks) = (Site::new(), Site::new());
    let held = lock(&site.root, &locks.root).unwrap();
    let refusal = lock(&site.root, &locks.root).unwrap_err();
    assert_eq!(refusal.place, site.root.path().display().to_string());
    assert_eq!(refusal.reason, "another run holds this project");
    assert_eq!(refusal.next, "wait until it ends, then try again");
    drop(held);
    drop(lock(&site.root, &locks.root).unwrap());
}

fn witnessed() {
    let site = Site::new();
    let (name, folder) = runner();
    let (exe, folders) = (std::env::current_exe().unwrap(), [folder]);
    let good = profile(&[check("test", &[&name, "--child", "eof"], 60_000, &[])]);
    let absent = profile(&[check("absent", &["zodchi-no-such-program"], 60_000, &[])]);
    let client = Isolation::Client(exe.clone());
    let ask = |wanted: &Profile, isolation: &Isolation, line: &str, code: &str| {
        let words = ["--witness", line, code].map(str::to_owned);
        let (witness, cancel) = ((exe.as_path(), &words[..]), AtomicBool::new(false));
        ready(
            wanted,
            site.root.path(),
            isolation,
            Dirs {
                locks: &site.folder.parent,
                programs: &folders,
            },
            witness,
            &cancel,
        )
    };
    assert_eq!(ask(&good, &client, "isolated", "0"), Ok(()));
    assert_eq!(ask(&good, &Isolation::Host, "isolated", "1"), Ok(()));
    for (line, code) in [("isolated", "1"), ("not isolated", "0")] {
        let reason = ask(&good, &client, line, code).unwrap_err();
        assert!(reason.ends_with(&format!("Output:\n{line}\n")), "{reason}");
    }
    let reason = ask(&absent, &client, "isolated", "1").unwrap_err();
    assert!(reason.contains("check absent"), "{reason}");
}
