//! Scenarios of reading a project: discovery, choice of profile and what stays unseen.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};
use zodchi_community::project::{self, Call, Calls, Project, Selection};
use zodchi_disk::{open_fleeting, Fault, Kind, Root};

pub const CASES: &[crate::Case] = &[
    ("community-project", finds),
    ("community-folder-secret", secret),
    ("community-protected", hides),
    ("community-project-package-scripts", package_scripts),
    ("community-project-literal-operands", literal_operands),
    ("community-binary", skips),
    ("community-profile-errors", refuses),
    ("community-profile-scoped-checks", scoped_checks),
    ("community-folders", gives),
    ("community-folder-errors", rejects),
    ("community-folder-exclusions", excludes),
    ("community-folder-limits", bounds),
    ("community-routines-external", calls_outside),
    ("community-routines-external-limit", calls_bounded),
];

const CHECK: &str = r#"{"name":"unit","argv":["cargo","test"],"timeoutMs":60000}"#;
/// A test policy that requires `tests/guard.rs`.
const GUARD: &str = concat!(
    r#","testPolicy":{"newTests":false,"requirements":[{"check":"unit","kind":"unit","#,
    r#""path":"tests/guard.rs","exit":1,"marker":"GUARD-FAILED","enabled":true}]}"#
);

const STRONG: &[u8] = b"HIDDEN parcel courier depot\n";
/// The mark of a file that is only read because the profile does not allow to edit it.
const OUTSIDE: &str = "(for reading only: the profile does not allow to edit it)";

/// A temporary folder that removes what it made.
struct Folder {
    root: Root,
    base: PathBuf,
    made: Vec<(PathBuf, bool)>,
}

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let (id, number) = (std::process::id(), NEXT.fetch_add(1, Relaxed));
        let base = PathBuf::from(format!("zodchi-read-{id}-{number}-{}", time.as_nanos()));
        let root = open_fleeting(&std::env::temp_dir()).unwrap();
        root.make_folder(&base).unwrap();
        let made = vec![(base.clone(), true)];
        Self { root, base, made }
    }

    fn inside(&self, path: &str) -> PathBuf {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.fold(self.base.clone(), |at, part| at.join(part))
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(self.inside(path))
    }

    fn folder(&mut self, path: &str) {
        let mut at = self.base.clone();
        for part in path.split('/') {
            at.push(part);
            if !self.made.iter().any(|(made, _)| *made == at) {
                self.root.make_folder(&at).unwrap();
                self.made.push((at.clone(), true));
            }
        }
    }

    fn write(&mut self, path: &str, bytes: &[u8]) {
        if let Some((parent, _)) = path.rsplit_once('/') {
            self.folder(parent);
        }
        let file = self.inside(path);
        drop(self.root.stage(&file, bytes, 0o644).unwrap());
        self.made.push((file, false));
    }

    fn profile(&mut self, at: &str, name: &str, files: &[&str], extra: &str) {
        let files = files.join("\",\"");
        let text = format!(
            r#"{{"version":1,"name":"{name}","files":["{files}"],"checks":[{CHECK}]{extra}}}"#
        );
        self.write(
            &format!("{at}.zodchi/profiles/{name}.json"),
            text.as_bytes(),
        );
    }

    /// The profile "work" whose lists of files and folders are written as given.
    fn scoped(&mut self, lists: &str) {
        let text = format!(r#"{{"version":1,"name":"work",{lists},"checks":[{CHECK}]}}"#);
        self.write(".zodchi/profiles/work.json", text.as_bytes());
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        for (path, folder) in self.made.iter().rev() {
            if *folder {
                self.root.remove_folder(path).ok();
            } else if let Ok(pin) = self.root.pin(path) {
                self.root.remove(pin).ok();
            }
        }
    }
}

/// The chosen profile, the shown paths and the request text.
fn ask(start: &Path, paths: &[&str]) -> (String, Vec<String>, String) {
    let found = project::open(start).unwrap();
    let (profile, prepared) = found.prepare("parcel courier depot", paths).unwrap();
    let paths = prepared.files.into_iter().map(|file| file.path).collect();
    (profile.name().to_owned(), paths, prepared.text)
}

/// The place and the reason of a refused request.
fn refused(start: &Path, paths: &[&str]) -> (String, String) {
    let found = project::open(start).unwrap();
    let refusal = found.prepare("parcel courier depot", paths).err().unwrap();
    (refusal.place, refusal.reason)
}

/// A refused name beside a valid file, with its own reason.
fn bad(start: &Path, valid: &str, path: &str, expected: &str) {
    let (place, reason) = refused(start, &[valid, path]);
    assert_eq!(place, path);
    assert!(reason.contains(expected), "{path}: {reason}");
}

fn finds() {
    let mut folder = Folder::new();
    folder.profile("", "outer", &["outer.rs"], "");
    folder.write("outer.rs", b"parcel courier depot outer\n");
    folder.profile("inner/", "alpha", &["c.rs", "a.rs"], "");
    folder.write("inner/a.rs", b"fn parcel() {}\n");
    folder.write("inner/c.rs", b"fn route() {}\n");
    folder.folder("inner/deep/er");
    let (name, paths, text) = ask(&folder.path("inner/deep/er"), &[]);
    assert_eq!(name, "alpha");
    assert_eq!(paths, ["a.rs", "c.rs"]);
    assert!(!text.contains("outer"));

    let purpose = r#","purpose":"Ship parcels""#;
    folder.profile("tie/", "beta", &["shared.rs", "b.rs"], purpose);
    folder.profile("tie/", "alpha", &["shared.rs", "a.rs"], "");
    folder.write("tie/shared.rs", b"parcel courier depot\n");
    folder.write("tie/a.rs", b"parcel\n");
    folder.write("tie/b.rs", b"courier beta_only\n");
    let tie = folder.path("tie");
    let (name, paths, text) = ask(&tie, &["shared.rs"]);
    assert_eq!(name, "alpha");
    assert_eq!(paths, ["shared.rs"]);
    assert!(!text.contains("beta_only"));
    assert!(text.contains("Not shown: a.rs\n"));
    let (name, paths, _) = ask(&tie, &["shared.rs", "b.rs"]);
    assert_eq!(name, "beta");
    assert_eq!(paths, ["b.rs", "shared.rs"]);

    let (place, reason) = refused(&tie, &[]);
    assert_eq!(place, "files");
    assert!(reason.contains("alpha (no purpose) 1 KB"));
    assert!(reason.contains("beta (Ship parcels) 1 KB"));
    assert_eq!(refused(&tie, &["ghost.rs"]).0, "ghost.rs");

    folder.profile("tie/", "gamma", &["x.rs", "y.rs"], "");
    for file in ["tie/x.rs", "tie/y.rs", "tie/notes.md"] {
        folder.write(file, b"parcel\n");
    }
    for (named, chosen) in [
        (["a.rs", "b.rs"], "alpha"),
        (["b.rs", "a.rs"], "beta"),
        (["notes.md", "b.rs"], "beta"),
    ] {
        assert_eq!(ask(&tie, &named).0, chosen, "{named:?}");
    }
    assert_eq!(ask(&tie, &["a.rs", "x.rs", "y.rs"]).0, "alpha");
    let (_, paths, text) = ask(&tie, &["notes.md", "b.rs", "notes.md"]);
    assert_eq!(paths, ["b.rs", "notes.md"]);
    assert!(text.contains("=== b.rs\n"));
    assert!(text.contains(&format!("=== notes.md {OUTSIDE}\n")));
    let (place, reason) = refused(&tie, &["notes.md"]);
    assert_eq!(place, "files");
    assert!(reason.contains("at least one file"), "{reason}");
    assert!(reason.contains("beta (Ship parcels) 1 KB"), "{reason}");
}

fn hides() {
    #[cfg(windows)]
    windows_names();

    let mut folder = Folder::new();
    let hidden = [
        "src/locked.rs",
        "tests/guard.rs",
        ".env",
        "keys/server.pem",
        "id_rsa",
    ];
    let mut files = vec!["src/safe.rs", "zodchi.rules.json"];
    files.extend(hidden);
    folder.profile("", "work", &files, "");
    let rules = br#"{"protected":["SRC/Locked.rs"],"note":"HIDDEN parcel courier depot"}"#;
    folder.write("zodchi.rules.json", rules);
    folder.write("src/safe.rs", b"parcel\n");
    // The required test appears together with the profile that requires it.
    for path in hidden.iter().filter(|path| !path.starts_with("tests/")) {
        folder.write(path, STRONG);
    }
    let root = folder.path("");
    let (name, paths, text) = ask(&root, &[]);
    assert_eq!(
        (name.as_str(), paths),
        ("work", vec!["src/safe.rs".to_owned()])
    );
    assert!(!text.contains("HIDDEN"));

    folder.profile("", "guard", &["src/other.rs"], GUARD);
    folder.write("tests/guard.rs", STRONG);
    let (_, paths, text) = ask(&root, &["src/safe.rs"]);
    assert_eq!(paths, ["src/safe.rs"]);
    assert!(!text.contains("HIDDEN") && !text.contains("Not shown:"));
    for (path, expected) in [
        ("src/locked.rs", "protect"),
        ("tests/guard.rs", "required test"),
        ("zodchi.rules.json", "zodchi.rules.json is never shown"),
        (".git/config", ".git is never shown"),
        (".zodchi/profiles/work.json", ".zodchi is never shown"),
    ] {
        bad(&root, "src/safe.rs", path, expected);
    }
    for path in [".env", "keys/server.pem", "id_rsa"] {
        bad(&root, "src/safe.rs", path, "sensitive");
    }
    for path in ["../outside.rs", "/outside.rs", "C:/outside.rs"] {
        bad(&root, "src/safe.rs", path, "outside the project");
    }

    let mut python = Folder::new();
    python.scoped(r#""folders":["."]"#);
    python.write("app/main.py", b"parcel\n");
    let settings = ["app/pyrightconfig.json", "app/.pylintrc", "app/pylintrc"];
    for path in settings {
        python.write(path, STRONG);
    }
    let root = python.path("");
    assert_eq!(ask(&root, &[]).1, ["app/main.py"]);
    assert_eq!(patched(&root, &["app/main.py"]), ["app/main.py"]);
    for path in settings {
        barred(&root, path);
    }

    for path in [".git/config", ".zodchi/profiles/notes.txt"] {
        let mut folder = Folder::new();
        folder.profile("", "work", &["safe.rs", path], "");
        folder.write("safe.rs", b"parcel\n");
        folder.write(path, STRONG);
        // The profile reader may refuse such a path; once read, it stays unseen.
        if project::open(&folder.path("")).is_ok() {
            assert_eq!(ask(&folder.path(""), &[]).1, ["safe.rs"]);
            assert_eq!(refused(&folder.path(""), &[path]).0, path);
        }
    }
}

fn skips() {
    let mut folder = Folder::new();
    let files = ["missing.rs", "bad.rs", "zero.rs", "big.rs", "safe.rs"];
    folder.profile("", "work", &files, "");
    folder.write("bad.rs", b"parcel courier depot \xff\n");
    folder.write("zero.rs", b"parcel courier depot \0\n");
    folder.write("big.rs", &b"parcel courier depot\n".repeat(60_000));
    folder.write("safe.rs", b"parcel\n");
    assert_eq!(ask(&folder.path(""), &[]).1, ["safe.rs"]);
    for (path, expected) in [
        ("missing.rs", "does not exist"),
        ("bad.rs", "binary"),
        ("zero.rs", "binary"),
        ("big.rs", "larger than 1 MiB"),
    ] {
        bad(&folder.path(""), "safe.rs", path, expected);
    }
    let mut edge = format!("{}\n", " ".repeat(1023)).repeat(1024);
    folder.write("edge.txt", edge.as_bytes());
    edge.push(' ');
    folder.write("over.txt", edge.as_bytes());
    let (_, paths, _) = ask(&folder.path(""), &["safe.rs", "edge.txt"]);
    assert_eq!(paths, ["edge.txt", "safe.rs"]);
    bad(&folder.path(""), "safe.rs", "over.txt", "larger than 1 MiB");

    // No link fixture: the mapping of the disk error is checked itself.
    let fault = |kind| Fault {
        kind,
        place: "disk".to_owned(),
        reason: "why".to_owned(),
        next: "then".to_owned(),
    };
    let link = project::unreadable("link.rs", fault(Kind::Link));
    assert_eq!(link.place, "link.rs");
    assert!(link.reason.contains("link"), "{}", link.reason);
    let other = project::unreadable("link.rs", fault(Kind::Denied));
    assert_eq!(
        (other.place.as_str(), other.reason.as_str()),
        ("disk", "why")
    );
}

fn refuses() {
    let create = "run init and do what its answer says; when nothing can be saved, make the change without zodchi-community";
    let mut folder = Folder::new();
    let refusal = project::open(&folder.path("")).err().unwrap();
    assert_eq!(refusal.next, create);
    folder.folder(".zodchi/profiles");
    let refusal = project::open(&folder.path("")).err().unwrap();
    assert_eq!(refusal.next, create);
    folder.profile("", "a", &["safe.rs"], "");
    folder.write(".zodchi/profiles/b.json", b"{");
    let refusal = project::open(&folder.path("")).err().unwrap();
    assert_eq!(refusal.place, ".zodchi/profiles/b.json");
    assert!(refusal.next.starts_with("fix this profile"));
}

fn scoped_checks() {
    for (argv, extra) in [
        (r#""node","show.mjs","{changed}""#, r#","paths":["src"]"#),
        (r#""node","show.mjs""#, r#","paths":["src"]"#),
    ] {
        for scope in [r#""folders":["."]"#, r#""files":["a.js"]"#] {
            let mut folder = Folder::new();
            let check = format!(r#"{{"name":"show","argv":[{argv}],"timeoutMs":60000{extra}}}"#);
            let text = format!(r#"{{"version":1,"name":"work",{scope},"checks":[{check}]}}"#);
            folder.write(".zodchi/profiles/work.json", text.as_bytes());
            project::open(&folder.path("")).unwrap();
        }
    }
}

/// The names whose texts a patch of these paths works with.
fn patched(start: &Path, paths: &[&str]) -> Vec<String> {
    let found = project::open(start).unwrap();
    let (_, files) = found.editable(paths).unwrap();
    files.into_iter().map(|file| file.0.to_owned()).collect()
}

#[cfg(windows)]
fn windows_names() {
    let mut folder = Folder::new();
    let safe = "ДанныеПлюс/Открыто.rs";
    let hidden = ["Секрет.rs", "Данные/Внутри.rs", "Данные/Еще/Файл.rs"];
    folder.profile("", "work", &[safe, hidden[0], hidden[1], hidden[2]], "");
    folder.write(
        "zodchi.rules.json",
        r#"{"protected":["СЕКРЕТ.RS","дАнНыЕ","Будущее/Файл.rs"]}"#.as_bytes(),
    );
    folder.write(safe, b"parcel\n");
    for path in hidden {
        folder.write(path, STRONG);
    }
    let root = folder.path("");
    let (_, paths, text) = ask(&root, &[]);
    assert_eq!(paths, [safe]);
    assert!(!text.contains("HIDDEN"));
    assert_eq!(patched(&root, &[safe]), [safe]);
    for path in hidden {
        bad(&root, safe, path, "protect");
        barred(&root, path);
        let found = project::open(&root).unwrap();
        assert!(found.prepare("parcel", &[path]).is_err());
        assert_eq!(found.touched(), (0, 0));
    }

    let mixed = folder.inside("дАННЫЕпЛЮС/оТКРЫТО.RS");
    let mut bytes = Vec::new();
    folder.root.stat(&mixed).unwrap();
    folder.root.read(&mixed, 1024, &mut bytes).unwrap();
    assert_eq!(bytes, b"parcel\n");
    drop(folder.root.pin(&mixed).unwrap());
    let fresh = folder.inside("дАННЫЕпЛЮС/Новый.rs");
    drop(folder.root.stage(&fresh, b"fresh", 0o644).unwrap());
    folder.made.push((fresh, false));
    bytes.clear();
    folder
        .root
        .read(&folder.inside("ДанныеПлюс/Новый.rs"), 1024, &mut bytes)
        .unwrap();
    assert_eq!(bytes, b"fresh");

    windows_aliases("LongProtectedFile.rs", "LONGPR~1.RS", false);
    windows_aliases("LongPrivateFolder", "LONGPR~1", true);
}

#[cfg(windows)]
fn windows_aliases(long: &str, short: &str, parent: bool) {
    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    folder.write("safe.rs", b"parcel\n");
    let original = if parent {
        format!("{long}/inside.rs")
    } else {
        long.to_owned()
    };
    folder.write(&original, STRONG);
    // Only exercise a real alternate spelling of the object we just created.
    // Volumes without short names, or with a different generated name, skip it.
    let Ok(alias) = std::fs::canonicalize(folder.path(short)) else {
        return;
    };
    if alias != std::fs::canonicalize(folder.path(long)).unwrap() {
        return;
    }
    let root = folder.path("");
    let contents = |dir: &str| {
        let mut names: Vec<_> = folder
            .root
            .list(&folder.inside(dir), 100)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        names
    };
    let directory = if parent { long } else { "" };
    let before = contents(directory);
    let targets = if parent {
        vec![format!("{short}/inside.rs"), format!("{short}/missing.rs")]
    } else {
        vec![short.to_owned()]
    };
    for target in &targets {
        let path = folder.inside(target);
        let denied = |fault: Fault| assert_ne!(fault.kind, Kind::Missing, "{target}");
        denied(folder.root.stat(&path).err().unwrap());
        let mut bytes = Vec::new();
        denied(folder.root.read(&path, 1024, &mut bytes).err().unwrap());
        assert!(bytes.is_empty());
        denied(folder.root.pin(&path).err().unwrap());
        denied(folder.root.stage(&path, b"changed", 0o644).err().unwrap());
        let found = project::open(&root).unwrap();
        assert!(found.prepare("parcel", &[target]).is_err());
        assert!(found.editable(&[target]).is_err());
    }
    assert_eq!(contents(directory), before);
    let mut bytes = Vec::new();
    folder
        .root
        .read(&folder.inside(&original), 1024, &mut bytes)
        .unwrap();
    assert_eq!(bytes, STRONG);

    // Even an absent leaf cannot make an aliased declaration trustworthy.
    let declaration = targets.last().unwrap();
    let rules = format!(r#"{{"protected":["{declaration}"]}}"#);
    folder.write("zodchi.rules.json", rules.as_bytes());
    assert!(project::open(&root).is_err());
}

/// A patch of this path is refused.
fn barred(start: &Path, path: &str) {
    let found = project::open(start).unwrap();
    let refusal = found.editable(&[path]).err().unwrap();
    assert_eq!(refusal.place, path);
    assert_eq!(found.touched(), (0, 0), "{path}");
}

fn gives() {
    for lists in [r#""folders":["src"]"#, r#""files":[],"folders":["src"]"#] {
        let mut folder = Folder::new();
        folder.scoped(lists);
        for file in ["src/b.rs", "src/a/c.rs", "srcx/d.rs", "zodchi-folders-only"] {
            folder.write(file, b"parcel\n");
        }
        let root = folder.path("");
        assert_eq!(ask(&root, &[]).1, ["src/a/c.rs", "src/b.rs"]);
        assert_eq!(ask(&root, &["src/b.rs"]).1, ["src/b.rs"]);
        assert_eq!(patched(&root, &["src/a/c.rs"]), ["src/a/c.rs"]);
        let (_, _, text) = ask(&root, &["src/b.rs", "srcx/d.rs"]);
        assert!(text.contains(&format!("=== srcx/d.rs {OUTSIDE}\n")));
        barred(&root, "srcx/d.rs");
        barred(&root, "zodchi-folders-only");
    }

    let mut folder = Folder::new();
    folder.scoped(r#""files":["build/gen.rs","src/b.rs"],"folders":[".","src"]"#);
    for file in ["src/b.rs", "src/a/c.rs", "srcx/d.rs", "build/gen.rs"] {
        folder.write(file, b"parcel\n");
    }
    let found = project::open(&folder.path("")).unwrap();
    let (_, prepared) = found.prepare("parcel courier depot", &[]).unwrap();
    let paths: Vec<&str> = prepared.files.iter().map(|file| &*file.path).collect();
    let all = ["build/gen.rs", "src/a/c.rs", "src/b.rs", "srcx/d.rs"];
    assert_eq!(paths, all);
    assert_eq!(found.touched(), (1, 4));
    assert_eq!(
        patched(&folder.path(""), &["build/gen.rs"]),
        ["build/gen.rs"]
    );
}

fn rejects() {
    let numbered = |count: usize| {
        let folders: Vec<String> = (0..count).map(|n| format!("\"d{n}\"")).collect();
        format!(r#""folders":[{}]"#, folders.join(","))
    };
    let mut folder = Folder::new();
    folder.scoped(&numbered(64));
    assert!(project::open(&folder.path("")).is_ok());
    let many = numbered(65);
    for lists in [
        r#""folders":"src""#,
        r#""folders":null"#,
        r#""folders":[1]"#,
        r#""folders":[]"#,
        many.as_str(),
        r#""folders":["src","src"]"#,
        r#""folders":["src","SRC"]"#,
        r#""folders":[".","."]"#,
        r#""folders":[""]"#,
        r#""folders":["/src"]"#,
        r#""folders":["C:/src"]"#,
        r#""folders":["../src"]"#,
        r#""folders":["src/../lib"]"#,
        r#""folders":["a"],"folders":["b"]"#,
        r#""files":null,"folders":["src"]"#,
        r#""files":"a.rs","folders":["src"]"#,
        r#""files":[1],"folders":["src"]"#,
        r#""files":["../a.rs"],"folders":["src"]"#,
        r#""folders":["src"],"unknown":true"#,
    ] {
        let mut folder = Folder::new();
        folder.scoped(lists);
        let Err(refusal) = project::open(&folder.path("")) else {
            panic!("accepted: {lists}");
        };
        assert_eq!(refusal.place, ".zodchi/profiles/work.json", "{lists}");
        assert!(refusal.next.starts_with("fix this profile"), "{lists}");
    }
}

fn excludes() {
    let mut folder = Folder::new();
    folder.scoped(&format!(r#""folders":["."]{GUARD}"#));
    let rules = br#"{"protected":["src/locked.rs"],"note":"HIDDEN"}"#;
    folder.write("zodchi.rules.json", rules);
    folder.write("src/safe.rs", b"parcel\n");
    let skipped = "node_modules target dist build out obj bin vendor coverage __pycache__ venv";
    let mut context: Vec<String> = skipped
        .split(' ')
        .map(|name| format!("src/{name}/a.rs"))
        .collect();
    context.extend([".hidden.rs", ".hidden/a.rs", "src/.cache/a.rs"].map(str::to_owned));
    let never = [
        ("config/zodchi-test-policy.json", "protect"),
        ("src/locked.rs", "protect"),
        ("tests/guard.rs", "required test"),
        (".git/config", ".git is never shown"),
        (".zodchi/notes.txt", ".zodchi is never shown"),
        (".env", "sensitive"),
        ("keys/server.pem", "sensitive"),
        ("id_rsa", "sensitive"),
    ];
    let written = context.iter().map(String::as_str);
    for path in written.chain(never.map(|one| one.0)) {
        folder.write(path, STRONG);
    }
    folder.write("bad.rs", b"parcel \xff\n");
    folder.write("zero.rs", b"parcel \0\n");
    let root = folder.path("");
    let (_, paths, text) = ask(&root, &[]);
    assert_eq!(paths, ["src/safe.rs"]);
    assert!(!text.contains("HIDDEN"));
    for path in &context {
        let (_, _, text) = ask(&root, &["src/safe.rs", path]);
        assert!(text.contains(&format!("=== {path} {OUTSIDE}\n")));
        barred(&root, path);
    }
    let rules = ("zodchi.rules.json", "is never shown");
    for (path, expected) in never.into_iter().chain([rules]) {
        bad(&root, "src/safe.rs", path, expected);
        barred(&root, path);
    }
    barred(&root, "Build/a.rs");
    for path in ["bad.rs", "zero.rs"] {
        bad(&root, "src/safe.rs", path, "binary");
    }
    let found = project::open(&root).unwrap();
    for (path, reason) in [
        ("bad.rs", "not UTF-8"),
        ("zero.rs", "NUL"),
        ("src/new.rs", "does not exist"),
    ] {
        let refusal = found.editable(&[path]).err().unwrap();
        assert_eq!(refusal.place, path);
        assert!(refusal.reason.contains(reason), "{refusal:?}");
        assert!(refusal.next.contains("send the whole patch again"));
    }

    for parent in [".", "src"] {
        let mut scope = Folder::new();
        scope.scoped(&format!(r#""folders":["{parent}"]"#));
        scope.write("src/safe.rs", b"parcel\n");
        scope.write("bin/a.rs", STRONG);
        scope.write("src/bin/a.rs", STRONG);
        let start = scope.path("");
        assert_eq!(ask(&start, &[]).1, ["src/safe.rs"]);
        barred(&start, "bin/a.rs");
        barred(&start, "src/bin/a.rs");
    }
    let mut scope = Folder::new();
    scope.scoped(r#""folders":["bin","src/bin","src/.hidden/bin"]"#);
    let allowed = ["bin/a.rs", "src/bin/deep/b.rs"];
    let excluded = [
        "bin/target/a.rs",
        "src/bin/deep/build/a.rs",
        "src/bin/bin/a.rs",
        "src/bin/.hidden/a.rs",
        "src/.hidden/bin/a.rs",
        "binary/a.rs",
        "src/binary/a.rs",
    ];
    for path in allowed {
        scope.write(path, b"parcel\n");
    }
    for path in excluded {
        scope.write(path, STRONG);
    }
    let start = scope.path("");
    assert_eq!(ask(&start, &[]).1, allowed);
    assert_eq!(ask(&start, &allowed).1, allowed);
    for path in excluded {
        barred(&start, path);
    }

    // No link fixture: the mapping of the disk error is checked itself.
    let fault = Fault {
        kind: Kind::Link,
        place: "disk".to_owned(),
        reason: "why".to_owned(),
        next: "then".to_owned(),
    };
    let link = project::unreadable("src/link.rs", fault);
    assert!(link.reason.contains("link"), "{}", link.reason);
}

fn bounds() {
    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    folder.folder("many");
    for number in 0..5000 {
        let file = folder.inside(&format!("many/f{number}.rs"));
        drop(folder.root.stage(&file, b"parcel\n", 0o644).unwrap());
        folder.made.push((file, false));
    }
    let found = project::open(&folder.path("")).unwrap();
    let named = ["many/f7.rs"];
    let (_, prepared) = found.prepare("parcel courier depot", &named).unwrap();
    assert_eq!(prepared.files.len(), 1);
    assert_eq!(found.touched(), (0, 1));
    let found = project::open(&folder.path("")).unwrap();
    assert_eq!(found.editable(&["many/f4999.rs"]).unwrap().1.len(), 1);
    assert_eq!(found.touched(), (0, 1));

    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    folder.write("a.rs", b"parcel\n");
    // Data below a folder is neither weighed nor read.
    folder.write("big.txt", &vec![b' '; 16_777_216 - 7]);
    folder.write("one.txt", b" ");
    let found = project::open(&folder.path("")).unwrap();
    let (_, prepared) = found.prepare("parcel courier depot", &[]).unwrap();
    let shown: Vec<&str> = prepared.files.iter().map(|file| &*file.path).collect();
    assert_eq!(shown, ["a.rs"]);
    assert_eq!(found.touched(), (1, 1));

    // Together with a.rs exactly 16 MiB of sources: the limit itself passes.
    folder.write("big.rs", &vec![b' '; 16_777_216 - 7]);
    let found = project::open(&folder.path("")).unwrap();
    let (_, prepared) = found.prepare("parcel courier depot", &[]).unwrap();
    assert_eq!(prepared.files.len(), 1);
    assert_eq!(found.touched(), (1, 2));

    folder.write("one.rs", b" ");
    folder.write("tests/guard.rs", b"parcel");
    let found = project::open(&folder.path("")).unwrap();
    let selection = found.select("parcel courier depot", &[]).unwrap().1;
    let Selection::Large(large) = selection else {
        panic!("more than 16 MiB were taken as a whole");
    };
    assert_eq!(large, ["a.rs", "big.rs", "one.rs"]);
    assert_eq!(found.touched(), (1, 0));
    let mut names: Vec<&str> = large.iter().map(String::as_str).collect();
    // Even a supplied candidate list cannot promote a check during ranking.
    names.push("tests/guard.rs");
    let words = ["parcel".to_owned()];
    let kept = found
        .sifted(&names, &words, &AtomicBool::new(false))
        .unwrap();
    assert_eq!(kept, [("a.rs".to_owned(), "parcel\n".to_owned())]);

    // A listed file is a candidate whatever its extension.
    let mut folder = Folder::new();
    folder.scoped(r#""files":["notes.txt"],"folders":["."]"#);
    for file in ["a.rs", "notes.txt", "other.txt"] {
        folder.write(file, b"parcel\n");
    }
    assert_eq!(ask(&folder.path(""), &[]).1, ["a.rs", "notes.txt"]);
}

/// A made-up key in a file that nobody named does not stop the work; a named one is refused.
fn secret() {
    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    let held = format!("parcel\n{}\n", crate::run::token());
    folder.write("a.rs", b"parcel\n");
    folder.write("held.rs", held.as_bytes());
    assert_eq!(ask(&folder.path(""), &[]).1, ["a.rs"]);
    let found = project::open(&folder.path("")).unwrap();
    let words = ["parcel".to_owned()];
    let kept = found.sifted(&["held.rs", "a.rs"], &words, &AtomicBool::new(false));
    assert_eq!(kept.unwrap(), [("a.rs".to_owned(), "parcel\n".to_owned())]);
    let refused = found.prepare("parcel", &["held.rs"]).unwrap_err();
    assert_eq!(refused.place, "held.rs");
    assert!(refused.reason.contains("secret"));
}

const STOCK: &str = "CommonModules/Stock/Ext/Module.bsl";

/// The calls of the chosen routines, as after `--files` with the first module.
fn calls(found: &Project, modules: &[(&str, &[&str])]) -> Calls {
    let named = [modules[0].0];
    let (profile, _) = found.select("parcel courier depot", &named).unwrap();
    found.calls(profile, modules).unwrap()
}

fn call(path: &str, line: usize, text: &str) -> Call {
    Call {
        path: path.to_owned(),
        line,
        text: text.to_owned(),
    }
}

fn calls_outside() {
    let goods = "Catalogs/Goods/Ext/ObjectModule.bsl";
    let form = "Catalogs/Goods/Forms/Main/Ext/Form/Module.bsl";
    let other = "CommonModules/Other/Ext/Module.bsl";
    let script = "CommonModules/z.os";
    let mut folder = Folder::new();
    folder.scoped(r#""folders":["CommonModules","Catalogs"]"#);
    let rules = br#"{"protected":["CommonModules/Locked"]}"#;
    folder.write("zodchi.rules.json", rules);
    let own = "Процедура Приход()\n    Stock.Приход();\nКонецПроцедуры\n";
    folder.write(STOCK, own.as_bytes());
    let own = "Процедура Проверить()\n    ЭтотОбъект.Проверить();\nКонецПроцедуры\n";
    folder.write(goods, own.as_bytes());
    let same = "Процедура П()\n    Объект.Проверить();\n    Проверить();\nКонецПроцедуры\n";
    folder.write(form, same.as_bytes());
    let strange = "Объект.Проверить();\n";
    folder.write("Catalogs/Other/Ext/ObjectModule.bsl", strange.as_bytes());
    let mixed = concat!(
        "Процедура Работа()\r\n",
        "    Stock.Приход();\r\n",
        "    Приход();\r\n",
        "    Другой.Приход();\r\n",
        "    // Stock.Приход();\r\n",
        "    stock.приход ();\r\n",
        "КонецПроцедуры\r\n",
    );
    folder.write(other, mixed.as_bytes());
    folder.write(script, "\u{feff}Stock.Приход();\r\n".as_bytes());
    // Protected, not 1C code and outside the folders of the profile.
    for path in [
        "CommonModules/Locked/Ext/Module.bsl",
        "CommonModules/checks/Ext/Module.bsl",
        "CommonModules/notes.txt",
        "outside/x.bsl",
    ] {
        folder.write(path, "Stock.Приход();\n".as_bytes());
    }
    let found = project::open(&folder.path("")).unwrap();
    let modules: [(&str, &[&str]); 2] = [(STOCK, &["Приход"]), (goods, &["Проверить"])];
    let expected = vec![
        call(form, 2, "    Объект.Проверить();"),
        call(other, 2, "    Stock.Приход();"),
        call(other, 6, "    stock.приход ();"),
        call(script, 1, "Stock.Приход();"),
    ];
    assert_eq!(calls(&found, &modules), Calls::Found(expected));
    // The named module, then one walk and each visible 1C candidate once.
    assert_eq!(found.touched(), (1, 7));
}

fn calls_bounded() {
    let sales = "CommonModules/Sales/Ext/Module.bsl";
    let target = "Процедура Приход()\nКонецПроцедуры\n";
    let caller = "Stock.Приход();\n";
    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    folder.write(STOCK, target.as_bytes());
    folder.write(sales, target.as_bytes());
    folder.write("a.bsl", caller.repeat(40).as_bytes());
    folder.write("b.bsl", "Sales.Провести();\n".repeat(40).as_bytes());
    let found = project::open(&folder.path("")).unwrap();
    let modules: [(&str, &[&str]); 2] = [(STOCK, &["Приход"]), (sales, &["Провести"])];
    let Calls::Found(lines) = calls(&found, &modules) else {
        panic!("small files were not looked up");
    };
    let places: Vec<(&str, usize)> = lines.iter().map(|one| (&*one.path, one.line)).collect();
    let first = (1..=40).map(|line| ("a.bsl", line));
    let second = (1..=20).map(|line| ("b.bsl", line));
    let expected: Vec<(&str, usize)> = first.chain(second).collect();
    assert_eq!(places, expected);

    let mut folder = Folder::new();
    folder.scoped(r#""folders":["."]"#);
    folder.write(STOCK, target.as_bytes());
    folder.write("a.bsl", caller.as_bytes());
    folder.write("data.txt", b" ");
    // Exactly 16 MiB of 1C code; the large file is weighed but is too long to be read.
    let rest = 16_777_216 - target.len() - caller.len();
    folder.write("big.bsl", &vec![b' '; rest]);
    let modules: [(&str, &[&str]); 1] = [(STOCK, &["Приход"])];
    let found = project::open(&folder.path("")).unwrap();
    let expected = vec![call("a.bsl", 1, "Stock.Приход();")];
    assert_eq!(calls(&found, &modules), Calls::Found(expected));
    assert_eq!(found.touched(), (1, 3));

    folder.write("one.os", b" ");
    let found = project::open(&folder.path("")).unwrap();
    assert_eq!(calls(&found, &modules), Calls::Skipped);
    // Only the named module was read, no candidate of the lookup.
    assert_eq!(found.touched(), (1, 1));
}

/// A package invocation names its checks indirectly. Include hooks, a nested
/// script, a cycle, a quoted path, and an unrelated start script.
fn package_scripts() {
    let manifest = r#"{"scripts":{
        "test":"npm run unit && node --require=./prep.cjs ./run.js",
        "pretest":"node 'lib/with space.mjs'",
        "posttest":"sh ../finish.sh",
        "unit":"node ./lib/assertions.js && npm run test",
        "postunit":"python lib/verify.py --config=lib/limits.json",
        "start":"node app.js"
    }}"#;
    let scripts = [
        "web/prep.cjs",
        "web/run.js",
        "web/lib/with space.mjs",
        "finish.sh",
        "web/lib/assertions.js",
        "web/lib/verify.py",
        "web/lib/limits.json",
    ];
    for argv in [
        r#""npm","--prefix","web","run","test""#,
        r#""npm","--prefix=./web","test""#,
        r#""npm.exe","run-script","test","--prefix","web""#,
    ] {
        let mut folder = Folder::new();
        let check = format!(r#"{{"name":"unit","argv":[{argv}],"timeoutMs":60000}}"#);
        let profile = format!(r#"{{"version":1,"name":"web","folders":["."],"checks":[{check}]}}"#);
        folder.write(".zodchi/profiles/web.json", profile.as_bytes());
        folder.write("web/package.json", manifest.as_bytes());
        for path in scripts.into_iter().chain(["web/app.js", "run.js"]) {
            folder.write(path, b"parcel\n");
        }
        let root = folder.path("");
        assert_eq!(ask(&root, &[]).1, ["run.js", "web/app.js"], "{argv}");
        let project = project::open(&root).unwrap();
        for path in scripts {
            let (_, ask) = project
                .prepare("parcel courier depot", &[path, "web/app.js"])
                .unwrap();
            assert!(
                ask.files
                    .iter()
                    .any(|file| file.path == path && file.read_only),
                "{path}"
            );
            assert!(ask
                .files
                .iter()
                .any(|file| file.path == "web/app.js" && !file.read_only));
            assert_eq!(refused(&root, &[path]).0, path);
            barred(&root, path);
        }
    }
}

/// Even a source operand of a build or type check is a literal reference.
/// Explain the conservative restriction without granting edit permission.
fn literal_operands() {
    let mut folder = Folder::new();
    let profile = r#"{"version":1,"name":"app","folders":["."],"checks":[
        {"name":"types","argv":["mypy","app.py"],"timeoutMs":60000},
        {"name":"build","argv":["npm","run","build"],"timeoutMs":60000}]}"#;
    folder.write(".zodchi/profiles/app.json", profile.as_bytes());
    folder.write(
        "package.json",
        br#"{"scripts":{"build":"esbuild src/index.js --bundle --outfile=dist/app.js"}}"#,
    );
    for path in ["src/index.js", "app.py", "src/other.js"] {
        folder.write(path, b"parcel\n");
    }
    let root = folder.path("");
    let opened = project::open(&root).unwrap();
    assert_eq!(ask(&root, &[]).1, ["src/other.js"]);
    for path in ["src/index.js", "app.py"] {
        let delegated = opened.prepare("edit", &[path]).err().unwrap();
        let direct = opened.editable(&[path]).err().unwrap();
        for refusal in [delegated, direct] {
            assert_eq!(refusal.place, path);
            assert!(refusal.next.contains("literal path"), "{refusal:?}");
            assert!(refusal.next.contains("user"));
        }
    }
}
