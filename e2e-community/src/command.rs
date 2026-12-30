//! Scenarios of the command: no provider and no Codex is ever started.

use crate::host::{check, runner};
use crate::model::exact_form;
use crate::Case;
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zodchi_community::ask::{prepare, search_outline, Refusal};
use zodchi_community::command::{
    execute, execute_in, parse, printed, start, Command, Mode, Process, Setup, Task, WARNING,
};
use zodchi_community::find;
use zodchi_community::host::Isolation;
use zodchi_community::model::{
    choice, estimate, request as built, search_choice, search_request, Patience,
};
use zodchi_community::run::Reply;
use zodchi_community::sift;
use zodchi_community::world::Model;
use zodchi_contract::{
    budget, window, Answer, Client, Event, Failure, FailureKind, Request, Schema, Spent, Usage,
};
use zodchi_disk::{open_fleeting, Root};

pub const CASES: &[Case] = &[
    ("community-command-grammar", grammar),
    ("community-command-demo", demo),
    ("community-command-model-settings", model_settings),
    ("community-command-do", does),
    ("community-command-files", limited),
    ("community-command-files-spaces", spaces),
    ("community-command-size", oversized),
    ("community-command-window", windows),
    ("community-command-profiles", profiles),
    ("community-command-returns", returns),
    ("community-command-ready", unready),
    ("community-command-idle-analyzer", idle_analyzer),
    ("community-command-witness-advice", witness_advice),
    ("community-command-failure", failure),
    ("community-command-diff", bounded),
    ("community-command-hunks", apart),
    ("community-command-read-only", reading),
    ("community-command-warning", warning),
    ("community-command-witness", witness),
    ("community-command-session", one_session),
    ("community-command-draft", drafts),
    ("community-command-haiku", haiku),
    ("community-command-luna", luna),
    ("community-command-routing-edge", routing_edge),
    ("community-command-return-window", return_window),
    ("community-command-search", searches),
    ("community-command-search-stop", search_stops),
    ("community-command-folders", folder_edits),
    ("community-command-folder-limit", folder_limit),
    ("community-command-words", words_search),
    ("community-command-words-stop", words_stop),
    ("community-command-words-tail", words_tail),
    ("community-command-words-gap", words_gap),
    ("community-command-words-narrow", words_narrow),
    ("community-command-routines", routines_edit),
    ("community-command-routines-search", routines_found),
    ("community-command-routines-stop", routines_stop),
    ("community-command-check-files", check_files),
    ("community-command-listed-checks", listed_checks),
    ("community-command-shared-checks", shared_checks),
];

const OLD: &str = "retry a\nkeep\n";
const NEW: &str = "fixed\nkeep\n";
const EDIT: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["fixed"]}]}"#;
const OTHER: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["other"]}]}"#;
const MORE: &str = r#"{"edits":[],"files":["c.txt","docs/d.txt"]}"#;
const STRANGE: &str = r#"{"edits":[{"file":"z.txt","start":1,"end":1,"lines":[]}]}"#;
const SAME: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["retry a"]}]}"#;
const OWN: &str =
    "the files are put back; do the task yourself from the named failure and send it through patch";
const DRAFTED: &str = "the files are put back; take the draft from the field draft, correct the named failure and send it through patch";
/// The drafts of the edits of `EDIT` and `OTHER` over the file of a new site.
const EDIT_DRAFT: &str =
    "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";
const OTHER_DRAFT: &str =
    "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+other\n keep\n*** End Patch\n";
const BYPASS: &str =
    "do not run do again; do the task through patch and tell the user what the reason names";
const PAID: &str = "do not run do again; tell the user that the call was paid and ask how to go on";
const UNKNOWN: &str =
    "do not run do again; tell the user that a call may have been paid and ask how to go on";
const UNSTARTED: &str =
    "nothing is wrong with the edit; install what the reason names and do not repeat before that";
const SEARCH: &str = "find with one search which files the change needs, without opening them, then run do again with --files, the files to change first";
/// The most tokens against which the first request of a default simple model is measured.
const SMALL: usize = 100_000;
const APPLIED: &str =
    "Applied. Only listed checks ran and passed. Compare the diff with the request. If it doesn't fit, rerun the command with corrections. Don't explore, reread files or repeat checks. Run at most one more short command, only if it can settle a real doubt left by the diff. Briefly report what you did, tested and didn't test. If nobody saw the change in the running program, say it wasn't tried there.";
const TWICE: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":3,"lines":["fn alpha() {","    retry twice;","    wait();","    step();"]},{"file":"a.txt","start":17,"end":19,"lines":["fn omega() {","    again();","    step();"]}]}"#;
const MIXED: &str = r#"{"edits":[{"file":"a.txt","start":1,"end":1,"lines":["fixed"]},{"file":"notes.md","start":1,"end":1,"lines":["changed"]}]}"#;
const BLOCKED: &str = r#"{"edits":[]}"#;
const NOTES: &str = "first note\nsecond note\n";
const FOLDERS: [&str; 6] = [
    "",
    "project",
    "project/.zodchi",
    "project/.zodchi/profiles",
    "lock",
    "user",
];

/// A project and a lock folder in the temporary folder, removed when dropped.
pub(crate) struct Site {
    temp: Root,
    base: PathBuf,
}

impl Site {
    /// A project whose one check is the runner in the given child mode.
    pub(crate) fn new(mode: &str) -> Site {
        Site::with(&runner().0, mode)
    }

    fn with(program: &str, mode: &str) -> Site {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let (id, number) = (std::process::id(), NEXT.fetch_add(1, Relaxed));
        let base = format!("zodchi-command-{id}-{number}-{}", time.as_nanos());
        let temp = open_fleeting(&std::env::temp_dir()).unwrap();
        let site = Site {
            temp,
            base: PathBuf::from(base),
        };
        for folder in FOLDERS {
            site.temp.make_folder(&site.inside(folder)).unwrap();
        }
        site.profile("site", &["a.txt"], (program, mode), "");
        site.put("project/a.txt", OLD);
        site
    }

    /// Writes a profile whose one check is a program in a child mode.
    fn profile(&self, name: &str, files: &[&str], check: (&str, &str), extra: &str) {
        let (program, mode) = check;
        let files = files.join("\",\"");
        let check = format!(
            r#"{{"name":"test","argv":["{program}","--child","{mode}"],"timeoutMs":60000}}"#
        );
        let text = format!(
            r#"{{"version":1,"name":"{name}","files":["{files}"],"checks":[{check}]{extra}}}"#
        );
        self.put(&format!("project/.zodchi/profiles/{name}.json"), &text);
    }

    /// Writes a profile whose check passes.
    fn allow(&self, name: &str, files: &[&str], extra: &str) {
        self.profile(name, files, (&runner().0, "eof"), extra);
    }

    /// Writes the one profile with these checks: a name, a child mode and a time limit each.
    pub(crate) fn checks(&self, checks: &[(&str, &str, u64)]) {
        let program = runner().0;
        let list: Vec<String> = checks
            .iter()
            .map(|&(name, mode, limit)| check(name, &[&program, "--child", mode], limit, &[]))
            .collect();
        let list = list.join(",");
        let text = format!(r#"{{"version":1,"name":"site","files":["a.txt"],"checks":[{list}]}}"#);
        self.put("project/.zodchi/profiles/site.json", &text);
    }

    fn inside(&self, path: &str) -> PathBuf {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.fold(self.base.clone(), |at, part| at.join(part))
    }

    /// Writes a file as somebody outside the run would.
    pub(crate) fn put(&self, path: &str, text: &str) {
        let path = self.inside(path);
        if let Ok(pin) = self.temp.pin(&path) {
            self.temp.remove(pin).unwrap();
        }
        drop(self.temp.stage(&path, text.as_bytes(), 0o644).unwrap());
    }

    pub(crate) fn text(&self) -> String {
        self.read("a.txt")
    }

    pub(crate) fn folder(&self, path: &str) {
        self.temp.make_folder(&self.inside(path)).unwrap();
    }

    pub(crate) fn drop(&self, path: &str) {
        let pin = self.temp.pin(&self.inside(path)).unwrap();
        self.temp.remove(pin).unwrap();
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.temp.pin(&self.inside("project").join(name)).is_ok()
    }

    pub(crate) fn read(&self, name: &str) -> String {
        let mut bytes = Vec::new();
        let path = self.inside("project").join(name);
        self.temp.read(&path, 1_048_576, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    pub(crate) fn task(&self, mode: Mode) -> Task {
        Task {
            mode,
            request: "retry".to_owned(),
            files: Vec::new(),
            project: self.temp.path().join(self.inside("project")),
        }
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        for folder in FOLDERS.iter().rev() {
            let path = self.inside(folder);
            for entry in self.temp.list(&path, 16).unwrap_or_default() {
                if let Ok(pin) = self.temp.pin(&path.join(&entry.name)) {
                    self.temp.remove(pin).ok();
                }
            }
            self.temp.remove_folder(&path).ok();
        }
    }
}

const BELOW: &str = r#"{"edits":[{"file":"src/b.txt","start":1,"end":1,"lines":["fixed"]}]}"#;
const BELOW_PATCH: &str =
    "*** Begin Patch\n*** Update File: src/b.txt\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";

/// A site whose profile lists `a.txt` and gives the folder `src` with one more file.
fn foldered() -> Site {
    let site = Site::new("eof");
    let program = runner().0;
    let unit = check("test", &[&program, "--child", "eof"], 60_000, &[]);
    let text = format!(
        r#"{{"version":1,"name":"site","files":["a.txt"],"folders":["src"],"checks":[{unit}]}}"#
    );
    site.put("project/.zodchi/profiles/site.json", &text);
    site.folder("project/src");
    site.put("project/src/b.txt", OLD);
    site
}

/// Removes the folder `src`, which the site itself does not know.
fn cleared(site: &Site, files: &[&str]) {
    for file in files {
        site.drop(&format!("project/src/{file}"));
    }
    site.temp
        .remove_folder(&site.inside("project/src"))
        .unwrap();
}

/// Files that define the checks, below the folder of the profile: every name of the table and
/// its families, other cases of letters and the paths that the check names.
const CHECK_FILES: &[&str] = &[
    "src/package.json",
    "src/package-lock.json",
    "src/npm-shrinkwrap.json",
    "src/pnpm-lock.yaml",
    "src/yarn.lock",
    "src/Cargo.toml",
    "src/Cargo.lock",
    "src/build.rs",
    "src/pyproject.toml",
    "src/setup.cfg",
    "src/setup.py",
    "src/tox.ini",
    "src/pytest.ini",
    "src/conftest.py",
    "src/jsconfig.json",
    "src/bsl-analyzer.toml",
    "src/requirements.txt",
    "src/requirements-dev.txt",
    "src/app.csproj",
    "src/app.sln",
    "src/app.props",
    "src/app.targets",
    "src/tsconfig.json",
    "src/tsconfig.build.json",
    "src/eslint.config.js",
    "src/next.config.mjs",
    "src/jest.config.cjs",
    "src/vite.config.ts",
    "src/vitest.config.mts",
    "src/tsup.config.cts",
    "src/upper/PACKAGE.JSON",
    "src/upper/Vite.Config.TS",
    "src/named.js",
    "src/win/other.js",
    "src/opt.js",
    "src/ruff.toml",
    "src/uv.lock",
    "src/pnpm-workspace.yaml",
    "src/global.json",
    "src/Makefile",
    "src/test_calculate.py",
    "src/calculate_test.py",
    "src/math.test.ts",
    "src/math.spec.js",
    "src/check-page.mjs",
    "src/upper/MATH.SPEC.TSX",
    "src/tests/fixture.bsl",
    "src/checks/fixture.os",
    "src/__tests__/fixture.ts",
];
/// The mark of such a file in the request.
const CHECK_MARK: &str = "(for reading only: the file defines the checks, and the lead changes it itself with the consent of the user)";
/// Sources that stay candidates, one with the name of a file that the check names elsewhere.
const CHECK_SOURCES: [&str; 2] = ["src/plain.js", "src/keep/named.js"];
const CHECK_FOLDERS: [&str; 6] = [
    "project/src/upper",
    "project/src/win",
    "project/src/keep",
    "project/src/tests",
    "project/src/checks",
    "project/src/__tests__",
];

/// Writes the profile with these files, the folder `src` and a check that names three sources.
fn checks_profile(site: &Site, files: &[&str]) {
    let program = runner().0;
    let argv = [
        program.as_str(),
        "--child",
        "eof",
        "./src/named.js",
        "src\\win\\other.js",
        "--config=src/opt.js",
    ];
    let unit = check("test", &argv, 60_000, &[]);
    let files = files.join("\",\"");
    let text = format!(
        r#"{{"version":1,"name":"site","files":["{files}"],"folders":["src"],"checks":[{unit}]}}"#
    );
    site.put("project/.zodchi/profiles/site.json", &text);
}

/// Files that define the checks are only read through a folder, refused by patch and editable
/// by direct patch only when the profile explicitly lists them.
fn check_files() {
    let site = foldered();
    for folder in CHECK_FOLDERS {
        site.folder(folder);
    }
    for path in CHECK_FILES.iter().chain(&CHECK_SOURCES) {
        site.put(&format!("project/{path}"), OLD);
    }
    checks_profile(&site, &["a.txt"]);
    checks_read(&site);
    checks_absent(&site);
    checks_refused(&site);
    checks_listed(&site);
    for path in CHECK_FILES.iter().chain(&CHECK_SOURCES) {
        site.drop(&format!("project/{path}"));
    }
    for folder in CHECK_FOLDERS {
        site.temp.remove_folder(&site.inside(folder)).unwrap();
    }
    cleared(&site, &["b.txt"]);
}

/// Named beside an editable file each is shown whole with its reason, and no edit of it passes.
fn checks_read(site: &Site) {
    let cancel = AtomicBool::new(false);
    let mut task = site.task(Mode::Do);
    task.files = vec!["a.txt".to_owned()];
    task.files
        .extend(CHECK_FILES.iter().map(|&path| path.to_owned()));
    let prompts = RefCell::new(Vec::new());
    let setup = recorded(site, &[EDIT], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    site.put("project/a.txt", OLD);
    let read_only = answer["read_only"].as_array().unwrap();
    assert_eq!(read_only.len(), CHECK_FILES.len(), "{answer}");
    for path in CHECK_FILES {
        assert!(read_only.iter().any(|one| one == path), "{path}: {answer}");
        let shown = format!("=== {path} {CHECK_MARK}\n1|retry a\n2|keep\n");
        assert!(prompts.borrow()[0].contains(&shown), "{path}");
    }

    let edit = r#"{"edits":[{"file":"src/named.js","start":1,"end":1,"lines":["fixed"]}]}"#;
    let replies = [edit, BLOCKED];
    let prompts = RefCell::new(Vec::new());
    let setup = recorded(site, &replies, &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    let told = "src/named.js is for reading only and must not be edited";
    assert!(prompts.borrow()[1].contains(told));
    assert_eq!(site.read("src/named.js"), OLD);
    assert_eq!(site.text(), OLD);
}

/// Without --files none of them is a candidate.
fn checks_absent(site: &Site) {
    let cancel = AtomicBool::new(false);
    let prompts = RefCell::new(Vec::new());
    let task = site.task(Mode::Do);
    let setup = recorded(site, &[EDIT], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    site.put("project/a.txt", OLD);
    let prompts = prompts.borrow();
    for path in CHECK_SOURCES {
        assert!(prompts[0].contains(&format!("=== {path}\n")), "{path}");
    }
    for path in CHECK_FILES {
        assert!(!prompts[0].contains(path), "{path}");
    }
}

/// patch refuses each by its name, without a model call and without a write.
fn checks_refused(site: &Site) {
    let (cancel, asked) = (AtomicBool::new(false), Cell::new(0));
    let task = site.task(Mode::Patch);
    for path in CHECK_FILES {
        let patch = BELOW_PATCH.replace("src/b.txt", path);
        let setup = scripted(site, &[], &asked);
        let (answer, _) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
        assert_eq!(answer["ok"], false, "{answer}");
        assert!(answer["place"] == *path, "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("defines the checks"), "{reason}");
        assert!(reason.contains("the lead changes it itself with the consent of the user"));
        assert_eq!(site.read(path), OLD);
    }
    assert_eq!(asked.get(), 0);
}

/// A check named by a different profile cannot be edited through a broad folder.
fn shared_checks() {
    let site = foldered();
    let protected = [
        "src/runner.py",
        "src/input.json",
        "src/verify.bsl",
        "src/option.js",
    ];
    for path in protected {
        site.put(&format!("project/{path}"), OLD);
    }
    let check = r#"{"name":"proof","argv":["python","./src//./RUNNER.py::test","--config=src/other/../option.js","src\\verify.bsl"],"timeoutMs":60000,"inputs":["src/input.json"]}"#;
    let profile =
        format!(r#"{{"version":1,"name":"other","files":["else.py"],"checks":[{check}]}}"#);
    site.put("project/.zodchi/profiles/other.json", &profile);
    let mut task = site.task(Mode::Do);
    task.files = protected
        .into_iter()
        .chain(["a.txt"])
        .map(str::to_owned)
        .collect();
    let (cancel, asked) = (AtomicBool::new(false), Cell::new(0));
    let (answer, code) = execute(
        &task,
        &mut "".as_bytes(),
        &cancel,
        scripted(&site, &[EDIT], &asked),
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    assert_eq!(asked.get(), 1);
    for path in protected {
        assert!(
            answer["read_only"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry == path),
            "{answer}"
        );
        let patch = BELOW_PATCH.replace("src/b.txt", path);
        let (answer, code) = execute(
            &site.task(Mode::Patch),
            &mut patch.as_bytes(),
            &cancel,
            scripted(&site, &[], &asked),
        );
        assert_eq!(code, 1, "{answer}");
        assert_eq!(answer["place"], path);
        assert_eq!(site.read(path), OLD);
        site.drop(&format!("project/{path}"));
    }
    cleared(&site, &["b.txt"]);
}

/// A profile file list is not permission to delegate changes to the checks.
/// The files-only and the mixed profiles must give the same answer.
fn listed_checks() {
    let site = Site::new("eof");
    let checks = ["package.json", "test_main.py", "build.rs"];
    for path in checks {
        site.put(&format!("project/{path}"), OLD);
    }
    let cancel = AtomicBool::new(false);
    for extra in ["", r#", "folders":["."]"#] {
        site.allow(
            "site",
            &["a.txt", "package.json", "test_main.py", "build.rs"],
            extra,
        );
        let mut task = site.task(Mode::Do);
        let prompts = RefCell::new(Vec::new());
        let setup = recorded(&site, &[EDIT], &prompts);
        let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 0, "{answer}");
        assert_eq!(site.text(), NEW);
        site.put("project/a.txt", OLD);
        for path in checks {
            assert!(!prompts.borrow()[0].contains(path), "{path}");
            task.files = vec![path.to_owned(), "a.txt".to_owned()];
            let edit = MIXED.replace("notes.md", path);
            let replies = [edit.as_str(), BLOCKED];
            let prompts = RefCell::new(Vec::new());
            let setup = recorded(&site, &replies, &prompts);
            let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
            assert_eq!(code, 1, "{answer}");
            assert_eq!(answer["read_only"][0], path);
            assert!(prompts.borrow()[0].contains(&format!("=== {path} {CHECK_MARK}")));
            assert!(prompts.borrow()[1].contains("must not be edited"));
            assert_eq!(site.text(), OLD);
            assert_eq!(site.read(path), OLD);
        }
    }
}

/// The explicit direct patch permission survives. The same file list cannot
/// make a check editable by a model, whether named or automatically discovered.
fn checks_listed(site: &Site) {
    checks_profile(
        site,
        &["a.txt", "src/build.rs", "src/named.js", "src/plain.js"],
    );
    let cancel = AtomicBool::new(false);
    for path in ["src/build.rs", "src/named.js", "src/plain.js"] {
        let edit =
            format!(r#"{{"edits":[{{"file":"{path}","start":1,"end":1,"lines":["fixed"]}}]}}"#);
        let patch = BELOW_PATCH.replace("src/b.txt", path);
        for (mode, files, input) in [
            (Mode::Do, vec![path.to_owned()], ""),
            (Mode::Do, Vec::new(), ""),
            (Mode::Patch, Vec::new(), patch.as_str()),
        ] {
            let denied = matches!(mode, Mode::Do) && path != "src/plain.js";
            let mut task = site.task(mode);
            task.files = files;
            let (replies, asked) = ([edit.as_str(), BLOCKED], Cell::new(0));
            let setup = scripted(site, &replies, &asked);
            let (answer, code) = execute(&task, &mut input.as_bytes(), &cancel, setup);
            if denied {
                assert_eq!(code, 1, "{answer}");
                assert_eq!(site.read(path), OLD, "{path}");
                if !task.files.is_empty() {
                    assert_eq!(asked.get(), 0, "{answer}");
                    assert_eq!(answer["place"], path);
                }
            } else {
                assert_eq!(code, 0, "{answer}");
                assert_eq!(site.read(path), NEW, "{path}");
                site.put(&format!("project/{path}"), OLD);
            }
        }
    }
}

fn requested(site: &Site, files: &[&str]) -> Task {
    let mut argv = arguments(&["do", "retry"]);
    if !files.is_empty() {
        argv.push(OsString::from("--files"));
        argv.extend(arguments(files));
    }
    argv.push(OsString::from("--project"));
    argv.push(site.task(Mode::Do).project.into_os_string());
    let Ok(Command::Run(task)) = parse(&argv) else {
        panic!("expected do: {argv:?}");
    };
    task
}

fn folder_edits() {
    for root in ["bin", "src/bin"] {
        let site = Site::new("eof");
        site.allow("site", &["a.txt"], &format!(r#","folders":["{root}"]"#));
        if root == "src/bin" {
            site.folder("project/src");
        }
        let dir = format!("project/{root}");
        site.folder(&dir);
        let path = format!("{root}/Мой файл.rs");
        let edit = EDIT.replace("a.txt", &path);
        for files in [vec![path.as_str()], vec![]] {
            site.put(&format!("project/{path}"), OLD);
            let task = requested(&site, &files);
            let prompts = RefCell::new(Vec::new());
            let replies = [edit.as_str()];
            let setup = recorded(&site, &replies, &prompts);
            let cancel = AtomicBool::new(false);
            let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
            assert_eq!(code, 0, "{answer}");
            assert_eq!(prompts.borrow().len(), 1);
            assert!(prompts.borrow()[0].contains(&format!("=== {path}\n1|retry a\n")));
            assert_eq!(site.read(&path), NEW);
            assert_eq!(site.text(), OLD);
        }
        site.drop(&format!("project/{path}"));
        site.temp.remove_folder(&site.inside(&dir)).unwrap();
        if root == "src/bin" {
            cleared(&site, &[]);
        }
    }

    let site = foldered();
    let cancel = AtomicBool::new(false);
    let mut named = site.task(Mode::Do);
    named.files = vec!["src/b.txt".to_owned()];
    let asked = Cell::new(0);
    let (answer, _) = execute(
        &named,
        &mut "".as_bytes(),
        &cancel,
        scripted(&site, &[BELOW], &asked),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!((asked.get(), site.read("src/b.txt")), (1, NEW.to_owned()));
    assert_eq!(site.text(), OLD);

    site.put("project/src/b.txt", OLD);
    let asked = Cell::new(0);
    let task = site.task(Mode::Patch);
    let (answer, _) = execute(
        &task,
        &mut BELOW_PATCH.as_bytes(),
        &cancel,
        scripted(&site, &[], &asked),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!((asked.get(), site.read("src/b.txt")), (0, NEW.to_owned()));
    assert_eq!(site.text(), OLD);

    let absent = BELOW_PATCH.replace("src/b.txt", "src/new.txt");
    let (answer, _) = execute(
        &task,
        &mut absent.as_bytes(),
        &cancel,
        scripted(&site, &[], &asked),
    );
    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(asked.get(), 0);
    assert!(!site.has("src/new.txt"));

    // Without --files only sources are taken from the folder.
    site.put("project/src/b.txt", OLD);
    site.put("project/src/c.js", "keep\n");
    let prompts = RefCell::new(Vec::new());
    let task = site.task(Mode::Do);
    let (answer, _) = execute(
        &task,
        &mut "".as_bytes(),
        &cancel,
        recorded(&site, &[EDIT], &prompts),
    );
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(prompts.borrow().len(), 1);
    for header in ["=== a.txt\n", "=== src/c.js\n"] {
        assert!(prompts.borrow()[0].contains(header), "{header}");
    }
    assert!(!prompts.borrow()[0].contains("src/b.txt"));
    cleared(&site, &["b.txt", "c.js"]);
}

/// A large image below a folder is neither weighed nor shown.
fn folder_limit() {
    let site = foldered();
    site.put("project/src/big.png", &" ".repeat(16_777_217));
    site.put("project/src/c.js", "keep\n");
    let (prompts, cancel) = (RefCell::new(Vec::new()), AtomicBool::new(false));
    let setup = recorded(&site, &[EDIT], &prompts);
    let task = site.task(Mode::Do);
    let (answer, _) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(site.text(), NEW);
    let prompts = prompts.into_inner();
    assert_eq!(prompts.len(), 1);
    let whole = "=== a.txt\n1|retry a\n2|keep\n=== src/c.js\n1|keep\n";
    assert!(prompts[0].ends_with(whole), "{}", prompts[0]);
    cleared(&site, &["b.txt", "big.png", "c.js"]);
}

const WORDS: &str = r#"{"words":["zebra"]}"#;

/// What the conversations of one run saw.
#[derive(Default)]
struct Heard {
    /// Each opening, the form of each question and each closing, in their order.
    events: Vec<&'static str>,
    /// The varying text of each question.
    asked: Vec<String>,
}

/// What goes wrong in a run.
#[derive(Clone, Copy)]
enum Trouble<'a> {
    Calm,
    /// The first call fails with an unknown payment.
    Unpaid,
    /// The user cancels as the first conversation closes, before the files are read.
    Cancel(&'a AtomicBool),
}

/// A client that tells the three forms of question apart.
struct Teller<'a> {
    replies: &'a [&'a str],
    heard: &'a RefCell<Heard>,
    unpaid: bool,
}

impl Client for Teller<'_> {
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        request: &Request,
        _: &AtomicBool,
        _: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        let parts = request.parts();
        let of = |form: &str| {
            let form = Schema::parse(form).unwrap();
            parts.schema.as_ref().map(Schema::text) == Some(form.text())
        };
        let form = if of(sift::SCHEMA) {
            "sift"
        } else if of(find::SCHEMA) {
            "find"
        } else if of(find::ROUTINES_SCHEMA) {
            "routines"
        } else {
            exact_form(parts.schema.as_ref());
            "edit"
        };
        let mut heard = self.heard.borrow_mut();
        let turn = heard.asked.len();
        heard.events.push(form);
        heard.asked.push(parts.varying.clone());
        if self.unpaid {
            return Err(broken(Spent::Unknown));
        }
        Ok(as_answer(reply(self.replies, turn)))
    }
}

/// The injected world whose every conversation is recorded.
#[allow(clippy::result_large_err)]
fn teller<'a>(
    site: &'a Site,
    replies: &'a [&'a str],
    heard: &'a RefCell<Heard>,
    trouble: Trouble<'a>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let unused: Model<'a> = Box::new(|_: &str| Err("replaced by the opener".to_owned()));
        let mut setup = injected(site, delegated, unused);
        let mut client = Teller {
            replies,
            heard,
            unpaid: matches!(trouble, Trouble::Unpaid),
        };
        setup.open = Box::new(
            move |_: &Request, _: &AtomicBool, body: &mut dyn FnMut(&mut dyn Client)| {
                heard.borrow_mut().events.push("open");
                body(&mut client);
                heard.borrow_mut().events.push("close");
                if let Trouble::Cancel(cancel) = trouble {
                    cancel.store(true, Relaxed);
                }
                Ok(())
            },
        );
        Ok(setup)
    }
}

/// The path of one source of a grown site.
fn module(number: usize) -> String {
    format!("src/service_module_number_{number:04}.js")
}

/// A source that declares `word`, with `notes` words of comment.
fn source(word: &str, notes: usize) -> String {
    format!("const {word} = 1;\n// {}\n", "note ".repeat(notes))
}

/// The folder site with more sources, of which one alone declares a rare word.
struct Grown {
    site: Site,
    count: usize,
}

impl Grown {
    fn new(count: usize, rare: usize, notes: usize) -> Grown {
        let site = foldered();
        for number in 0..count {
            let word = if number == rare {
                "zebra_tariff"
            } else {
                "steady"
            };
            let path = site.inside(&format!("project/{}", module(number)));
            let text = source(word, notes);
            drop(site.temp.stage(&path, text.as_bytes(), 0o644).unwrap());
        }
        Grown { site, count }
    }
}

impl Drop for Grown {
    fn drop(&mut self) {
        let sources = (0..self.count).map(module);
        for file in sources.chain(["src/b.txt".to_owned()]) {
            let path = self.site.inside(&format!("project/{file}"));
            if let Ok(pin) = self.site.temp.pin(&path) {
                self.site.temp.remove(pin).ok();
            }
        }
        let below = self.site.inside("project/src");
        self.site.temp.remove_folder(&below).ok();
    }
}

/// The choice of the file `path` and the edit of its first line.
fn answers(path: &str, line: &str) -> [String; 2] {
    let found = format!(r#"{{"files":["{path}"],"words":["zebra","tariff","rule"]}}"#);
    let edit = format!(
        r#"{{"edits":[{{"file":"{path}","start":1,"end":1,"lines":["{line}"]}}],"files":[]}}"#
    );
    [found, edit]
}

/// A rare word leads through a project too large for one outline to the one file to edit;
/// a small project is searched as before.
fn words_search() {
    let grown = Grown::new(3_000, 1_234, 30);
    let path = module(1_234);
    let [found, edit] = answers(&path, "const zebra_tariff = 2;");
    let replies = [WORDS, found.as_str(), edit.as_str()];
    let (heard, cancel) = (RefCell::new(Heard::default()), AtomicBool::new(false));
    let setup = teller(&grown.site, &replies, &heard, Trouble::Calm);
    let task = grown.site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let heard = heard.into_inner();
    let order = [
        "open", "sift", "close", "open", "find", "close", "open", "edit", "close",
    ];
    assert_eq!(heard.events, order);
    assert!(answer["found"]["words"][0] == "zebra", "{answer}");
    assert!(answer["found"]["named"][0] == path.as_str(), "{answer}");
    assert!(answer["spent"]["calls"] == 3, "{answer}");
    assert!(answer["spent"]["input"] == 60, "{answer}");
    assert!(answer["spent"]["output"] == 9, "{answer}");
    assert!(answer["spent"]["cached"] == 24, "{answer}");
    assert!(!heard.asked[2].contains(&module(0)), "{}", heard.asked[2]);
    assert_eq!(
        grown.site.read(&path),
        source("zebra_tariff", 30).replace("= 1", "= 2")
    );
    assert_eq!(grown.site.read(&module(0)), source("steady", 30));

    // The outline of a small project fits: two conversations as before and no words.
    let grown = Grown::new(200, 7, 300);
    let path = module(7);
    let [found, edit] = answers(&path, "const zebra_tariff = 2;");
    let replies = [found.as_str(), edit.as_str()];
    let heard = RefCell::new(Heard::default());
    let setup = teller(&grown.site, &replies, &heard, Trouble::Calm);
    let task = grown.site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let order = ["open", "find", "close", "open", "edit", "close"];
    assert_eq!(heard.borrow().events, order);
    assert!(answer["found"].get("words").is_none(), "{answer}");
    assert!(answer["spent"]["calls"] == 2, "{answer}");
}

/// A search by words that ends at its first step asks no more and writes nothing.
fn words_stop() {
    let site = foldered();
    // More than 16 MiB of sources, so that the words are asked for.
    site.put("project/src/big.js", &" ".repeat(16_777_217));
    let cancel = AtomicBool::new(false);
    let nothing = r#"{"words":["nothingholds"]}"#;
    for (replies, trouble, place, next) in [
        ([nothing], Trouble::Calm, "answer words", SEARCH),
        (["nonsense"], Trouble::Calm, "answer", SEARCH),
        ([WORDS], Trouble::Unpaid, "payment", UNKNOWN),
        ([WORDS], Trouble::Cancel(&cancel), "cancelled", "ask again"),
    ] {
        let heard = RefCell::new(Heard::default());
        let setup = teller(&site, &replies, &heard, trouble);
        let task = site.task(Mode::Do);
        let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        let told = answer["place"].as_str().unwrap();
        assert!(told.starts_with(place), "{answer}");
        assert!(answer["next"] == next, "{answer}");
        assert!(answer["state"] == "unchanged", "{answer}");
        assert!(answer.get("found").is_none(), "{answer}");
        if matches!(trouble, Trouble::Unpaid) {
            assert!(answer["spent"] == "unknown", "{answer}");
        } else {
            assert!(answer["spent"]["calls"] == 1, "{answer}");
        }
        assert_eq!(heard.borrow().events, ["open", "sift", "close"]);
        assert_eq!(site.text(), OLD);
    }
    cleared(&site, &["b.txt", "big.js"]);
}

/// Above 16 MiB of sources the words choose, and the tail of the order is left out so that
/// every kept file shows all its declarations.
fn words_tail() {
    let site = foldered();
    site.put("project/src/big.js", &" ".repeat(16_777_217));
    let declared: String = (0..800)
        .map(|number| format!("const zebra_{number:04} = 1;\n"))
        .collect();
    let names: Vec<String> = (0..8).map(|number| format!("d{number}.js")).collect();
    for name in &names {
        site.put(&format!("project/src/{name}"), &declared);
    }
    let [found, edit] = answers("src/d0.js", "const zebra_0000 = 2;");
    let replies = [WORDS, found.as_str(), edit.as_str()];
    let (heard, cancel) = (RefCell::new(Heard::default()), AtomicBool::new(false));
    let setup = teller(&site, &replies, &heard, Trouble::Calm);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let heard = heard.into_inner();
    let second = &heard.asked[1];
    let outline = second
        .find("=== src/")
        .and_then(|at| second.get(at..))
        .unwrap();
    assert!(outline.len() <= 96 * 1024, "{}", outline.len());
    // Five files of 800 declarations fit, six do not.
    assert_eq!(outline.matches("=== src/d").count(), 5);
    assert_eq!(outline.matches("const zebra_").count(), 4_000);
    assert!(outline.contains("=== src/d4.js (800 lines)\n"));
    assert!(!second.contains("src/d5.js") && !second.contains("big.js"));
    assert!(site
        .read("src/d0.js")
        .starts_with("const zebra_0000 = 2;\n"));
    assert_eq!(site.read("src/d1.js"), declared);
    let mut files = vec!["b.txt", "big.js"];
    files.extend(names.iter().map(String::as_str));
    cleared(&site, &files);
}

/// The estimate of the search question about `count` files with these declarations.
fn narrow_estimate(declared: &str, count: usize) -> usize {
    let names: Vec<String> = (0..count).map(|n| format!("src/d{n}.js")).collect();
    let files = names.iter().map(|name| (name.as_str(), declared));
    let files: Vec<(&str, &str)> = files.collect();
    let all = prepare("retry", &[], &files).unwrap();
    let outline = search_outline("retry", &all).unwrap();
    let chosen = search_choice(None, Some("1")).unwrap();
    estimate(&search_request(&chosen, "retry", &outline, 0).unwrap())
}

/// The question about the files does not fit the window of its model: the last files are left
/// out until it does, instead of a refusal after a paid call.
fn words_narrow() {
    let site = foldered();
    site.put("project/src/big.js", &" ".repeat(16_777_217));
    let declared: String = (0..200)
        .map(|number| {
            format!("const zebra_{number:04} = 'предел скидки постоянного покупателя';\n")
        })
        .collect();
    let names: Vec<String> = (0..8).map(|number| format!("d{number}.js")).collect();
    for name in &names {
        site.put(&format!("project/src/{name}"), &declared);
    }
    // The budget of this window is one token less than the question about two files.
    let two = narrow_estimate(&declared, 2);
    let tokens = two.saturating_mul(5).div_ceil(4) - 1;
    assert_eq!(budget(tokens), two - 1);
    let settings =
        format!(r#"{{"modelSettings":{{"claude-haiku-5-5":{{"autoCompactWindow":{tokens}}}}}}}"#);
    site.put("user/settings.json", &settings);
    let process = configured(&site, &[("CLAUDECODE", "1")]);
    let [found, edit] = answers("src/d0.js", "const zebra_0000 = 2;");
    let replies = [WORDS, found.as_str(), edit.as_str()];
    let (heard, cancel) = (RefCell::new(Heard::default()), AtomicBool::new(false));
    let setup = teller(&site, &replies, &heard, Trouble::Calm);
    let task = site.task(Mode::Do);
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let heard = heard.into_inner();
    let shown = heard.asked[1].matches("=== src/d").count();
    assert_eq!(shown, 1, "{answer}");
    assert!(heard.asked[1].contains("=== src/d0.js"));
    let mut files = vec!["b.txt", "big.js"];
    files.extend(names.iter().map(String::as_str));
    cleared(&site, &files);
}

const LARGE: &str = "src/big.bsl";
const NAMED: &str = r#"{"routines":[{"file":"src/big.bsl","change":["ГЛАВНАЯ","Нет"],"read":[]}]}"#;

/// A module of 90 KB: line 5 is the one to change, `Лишняя` is long and no part of the task.
fn large_module() -> String {
    let long = format!("\t// {}\r\n", "ж".repeat(45_000));
    let lines = [
        "\u{feff}Перем Общая;\r\n",
        "\r\n",
        "// Главное дело.\r\n",
        "Процедура Главная() Экспорт\r\n",
        "\tХ = 15;\r\n",
        "\tПомощь(Х);\r\n",
        "КонецПроцедуры\r\n",
        "Процедура Помощь(Х)\r\n",
        "КонецПроцедуры\r\n",
        "Процедура Лишняя()\r\n",
        &long,
        "\tГлавная();\r\n",
        "КонецПроцедуры\r\n",
    ];
    lines.concat()
}

fn with_module() -> Site {
    let site = foldered();
    site.put(&format!("project/{LARGE}"), &large_module());
    site.put(
        "project/src/form.bsl",
        "Процедура П()\r\n\tОбъект.Главная();\r\nКонецПроцедуры\r\n",
    );
    site
}

fn line_edit(line: usize, text: &str) -> String {
    format!(
        r#"{{"edits":[{{"file":"{LARGE}","start":{line},"end":{line},"lines":["{text}"]}}],"files":[]}}"#
    )
}

/// The simple model names the routine, the edit sees it with its links and not the rest; a
/// hidden line is returned, and all other bytes stay.
fn routines_edit() {
    let site = with_module();
    let (wrong, right) = (line_edit(11, "Х"), line_edit(5, "\\tХ = 20;"));
    let replies = [NAMED, wrong.as_str(), right.as_str()];
    let (heard, cancel) = (RefCell::new(Heard::default()), AtomicBool::new(false));
    let setup = teller(&site, &replies, &heard, Trouble::Calm);
    let mut task = site.task(Mode::Do);
    task.files = vec![LARGE.to_owned()];
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let heard = heard.into_inner();
    let events = ["open", "routines", "close", "open", "edit", "edit", "close"];
    assert_eq!(heard.events, events);
    assert!(heard.asked[0].contains("lines 3-7: Процедура Главная() Экспорт // Главное дело."));
    let seen = &heard.asked[1];
    for part in [
        "=== src/big.bsl (shown in part)\n",
        "Перем Общая;\n",
        "5|\tХ = 15;\n",
        "8|Процедура Помощь(Х)\n",
        "... lines 10 to 13 are not shown\n",
        "line 12 in Лишняя: Главная();\n",
        "each with its line: Лишняя 10\n",
        "src/form.bsl line 2: Объект.Главная();\n",
    ] {
        assert!(seen.contains(part), "{part}");
    }
    assert!(seen.len() < 6_000 && !seen.contains("жжж"));
    assert!(
        heard.asked[2].contains("not shown whole"),
        "{}",
        heard.asked[2]
    );
    let changed = large_module().replace("Х = 15;", "Х = 20;");
    assert!(site.read("src/big.bsl") == changed);
    let shown = answer["routines"].to_string();
    assert!(shown.contains(r#"["Главная","Помощь"]"#), "{shown}");
    assert_eq!(answer["spent"]["calls"], 3);
    cleared(&site, &["b.txt", "big.bsl", "form.bsl"]);
}

/// A search that finds a large module asks for its routines too; a small one stays whole.
fn routines_found() {
    let site = with_module();
    site.put("project/src/more.js", &"const zebra = 1;\n".repeat(20_000));
    let found = r#"{"files":["src/big.bsl"],"words":["главная","помощь","общая"]}"#;
    let right = line_edit(5, "\\tХ = 20;");
    let replies = [found, NAMED, right.as_str()];
    let (heard, cancel) = (RefCell::new(Heard::default()), AtomicBool::new(false));
    let setup = teller(&site, &replies, &heard, Trouble::Calm);
    let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let heard = heard.into_inner();
    let asked = ["find", "routines", "edit"];
    let events: Vec<&str> = asked
        .iter()
        .flat_map(|form| ["open", form, "close"])
        .collect();
    assert_eq!(heard.events, events);
    assert_eq!(answer["spent"]["calls"], 3);
    assert_eq!(answer["found"]["named"][0], LARGE);
    assert_eq!(answer["routines"][0]["file"], LARGE);
    assert!(site.read("src/big.bsl").contains("Х = 20;"));
    cleared(&site, &["b.txt", "big.bsl", "form.bsl", "more.js"]);
}

/// An unknown name, an unknown payment and a cancellation leave the module as it is and ask
/// for no edit.
fn routines_stop() {
    let site = with_module();
    let mut task = site.task(Mode::Do);
    task.files = vec![LARGE.to_owned()];
    let unknown = r#"{"routines":[{"file":"src/big.bsl","change":["Нет"],"read":[]}]}"#;
    let cancelled = AtomicBool::new(false);
    for (reply, trouble, place) in [
        (unknown, Trouble::Calm, "answer routines"),
        (NAMED, Trouble::Unpaid, "payment"),
        (NAMED, Trouble::Cancel(&cancelled), "cancelled"),
    ] {
        let calm = AtomicBool::new(false);
        let cancel = match trouble {
            Trouble::Cancel(cancel) => cancel,
            _ => &calm,
        };
        let replies = [reply];
        let heard = RefCell::new(Heard::default());
        let setup = teller(&site, &replies, &heard, trouble);
        let (answer, code) = execute(&task, &mut "".as_bytes(), cancel, setup);
        assert_ne!(code, 0, "{answer}");
        assert_eq!(answer["place"], place, "{answer}");
        assert_eq!(answer["state"], "unchanged");
        assert_eq!(heard.into_inner().events, ["open", "routines", "close"]);
        assert!(site.read("src/big.bsl") == large_module());
    }
    cleared(&site, &["b.txt", "big.bsl", "form.bsl"]);
}

/// The injected world: the host as isolation and a model that answers from the script.
pub(crate) fn scripted<'a>(
    site: &'a Site,
    replies: &'a [&'a str],
    asked: &'a Cell<usize>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let model: Model<'a> = Box::new(move |_: &str| {
            let turn = asked.replace(asked.get() + 1);
            Ok(reply(replies, turn))
        });
        Ok(injected(site, delegated, model))
    }
}

/// The same world with a model that keeps every request it gets.
pub(crate) fn recorded<'a>(
    site: &'a Site,
    replies: &'a [&'a str],
    prompts: &'a RefCell<Vec<String>>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let model: Model<'a> = Box::new(move |text: &str| {
            let mut prompts = prompts.borrow_mut();
            let turn = prompts.len();
            prompts.push(text.to_owned());
            Ok(reply(replies, turn))
        });
        Ok(injected(site, delegated, model))
    }
}

fn reply(replies: &[&str], turn: usize) -> Reply {
    let number = u64::try_from(turn).unwrap();
    Reply {
        text: replies[turn].to_owned(),
        input: 10 * (number + 1),
        output: number + 2,
        cached: Some(4 * (number + 1)),
        spent: Some(1),
    }
}

fn as_answer(reply: Reply) -> Answer {
    let usage = Usage {
        input: Some(reply.input),
        output: Some(reply.output),
        cached: reply.cached,
        cache_write: Some(0),
        ..Usage::default()
    };
    Answer {
        artifact: None,
        text: reply.text,
        models: Vec::new(),
        usage,
        fast: None,
        elapsed: Duration::ZERO,
    }
}

/// A client that asks an injected model: the scripts keep their texts and replies.
struct Injected<'a>(Model<'a>);

impl Client for Injected<'_> {
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        request: &Request,
        _: &AtomicBool,
        _: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        let reply = (self.0)(&request.parts().varying);
        Ok(as_answer(reply.unwrap()))
    }
}

/// What the counted conversation saw.
#[derive(Default)]
struct Seen {
    opened: usize,
    /// The edited file at each closing.
    closed: Vec<String>,
    /// The instructions, the constant and the varying text of each turn.
    asked: Vec<[String; 3]>,
    /// The provider, model and effort of each turn, with its window.
    reached: Vec<(String, usize)>,
    /// How many questions were searches.
    searched: usize,
}

/// A recording client. With `stop` its call cancels the run, waits for the flag of the
/// session and fails with the given payment.
struct Talk<'a> {
    replies: &'a [&'a str],
    seen: &'a RefCell<Seen>,
    stop: Option<(&'a AtomicBool, Spent)>,
}

fn broken(spent: Spent) -> Failure {
    Failure {
        kind: FailureKind::Closed,
        place: "the place".to_owned(),
        reason: "the reason".to_owned(),
        next: "the next step".to_owned(),
        spent,
        usage: None,
    }
}

impl Client for Talk<'_> {
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        request: &Request,
        flag: &AtomicBool,
        _: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        let parts = request.parts();
        // Only the question of a search has the other form.
        let search = Schema::parse(find::SCHEMA).unwrap();
        if parts.schema.as_ref().map(Schema::text) == Some(search.text()) {
            assert_eq!(self.seen.borrow().opened, 1);
            self.seen.borrow_mut().searched += 1;
        } else {
            exact_form(parts.schema.as_ref());
        }
        let turn = self.seen.borrow().asked.len();
        let texts = [&parts.instructions, &parts.constant, &parts.varying].map(String::clone);
        self.seen.borrow_mut().asked.push(texts);
        let effort = parts.effort.as_deref().unwrap_or_default();
        let name = format!("{}:{}:{effort}", parts.provider, parts.model);
        self.seen.borrow_mut().reached.push((name, request.window));
        let Some((cancel, spent)) = self.stop else {
            return Ok(as_answer(reply(self.replies, turn)));
        };
        cancel.store(true, Relaxed);
        let started = Instant::now();
        while !flag.load(Relaxed) && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(flag.load(Relaxed), "the cancellation was not forwarded");
        Err(broken(spent))
    }
}

/// A counting opener around the recording client, behind the adapter of the command.
/// With `launch` the opening fails.
#[allow(clippy::result_large_err)]
fn counted<'a>(
    site: &'a Site,
    replies: &'a [&'a str],
    seen: &'a RefCell<Seen>,
    stop: Option<(&'a AtomicBool, Spent)>,
    launch: Option<Spent>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let unused: Model<'a> = Box::new(|_: &str| Err("replaced by the opener".to_owned()));
        let mut setup = injected(site, delegated, unused);
        let mut client = Talk {
            replies,
            seen,
            stop,
        };
        setup.open = Box::new(
            move |_: &Request, _: &AtomicBool, body: &mut dyn FnMut(&mut dyn Client)| {
                let opened = seen.borrow().opened;
                seen.borrow_mut().opened = opened.saturating_add(1);
                if let Some(spent) = launch {
                    return Err(broken(spent));
                }
                body(&mut client);
                seen.borrow_mut().closed.push(site.text());
                Ok(())
            },
        );
        Ok(setup)
    }
}

/// One conversation for a run: opened once, kept over a correction and closed once, after
/// the restore.
fn one_session() {
    let site = Site::new("eof");
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(&site, &[STRANGE, EDIT], &seen, None, None);
    let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert!(answer["attempts"] == 2, "{answer}");
    assert!(answer["spent"]["calls"] == 2, "{answer}");
    let seen = seen.into_inner();
    assert_eq!((seen.opened, seen.closed), (1, vec![NEW.to_owned()]));
    let [first, back] = &seen.asked[..] else {
        panic!("two turns are expected");
    };
    assert_eq!(first[..2], back[..2]);
    assert!(back[1].is_empty());
    assert!(first[2].contains("=== a.txt"));
    assert!(!back[2].contains("=== "), "{}", back[2]);
    assert!(!back[2].contains(STRANGE), "{}", back[2]);

    let site = Site::new("loud");
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(&site, &[EDIT, OTHER, EDIT], &seen, None, None);
    let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    let seen = seen.into_inner();
    assert_eq!((seen.opened, seen.closed), (1, vec![OLD.to_owned()]));
    assert!(seen.asked.len() > 1);

    stopped_sessions();
    unopened_sessions();
    failed_sessions();
}

/// A stopped or unlaunched call keeps its cause and payment, and nothing follows it.
fn stopped_sessions() {
    for (spent, place) in [
        (Spent::No, "model"),
        (Spent::Yes, "payment"),
        (Spent::Unknown, "payment"),
    ] {
        let site = Site::new("eof");
        let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
        let setup = counted(&site, &[], &seen, Some((&cancel, spent)), None);
        let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        assert!(answer["place"] == place, "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.contains("cancelled by the user"), "{reason}");
        assert_eq!(reason.contains("the call was paid"), spent == Spent::Yes);
        let next = match spent {
            Spent::No => "check the model",
            Spent::Yes => PAID,
            Spent::Unknown => UNKNOWN,
        };
        assert!(answer["next"] == next, "{answer}");
        assert!(answer["attempts"] == 1, "{answer}");
        // Only a call that says that nothing was spent has a known cost.
        if spent == Spent::No {
            assert!(answer["spent"]["calls"] == 1, "{answer}");
            assert!(answer["spent"]["cached"].is_null(), "{answer}");
        } else {
            assert!(answer["spent"] == "unknown", "{answer}");
        }
        let seen = seen.into_inner();
        let counts = (seen.opened, seen.closed.len(), seen.asked.len());
        assert_eq!(counts, (1, 1, 1));
    }

    let site = Site::new("eof");
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(&site, &[], &seen, None, Some(Spent::No));
    let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert!(answer["place"] == "model", "{answer}");
    assert!(answer["route"] == "delegated", "{answer}");
    assert!(answer["attempts"] == 1, "{answer}");
    assert!(answer["spent"]["calls"] == 1, "{answer}");
    assert!(answer["spent"]["cached"].is_null(), "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("the reason"), "{reason}");
    let seen = seen.into_inner();
    assert_eq!((seen.opened, seen.asked.len()), (1, 0));
}

/// A client whose one call fails without any stop.
struct Refusing(Option<Failure>);

impl Client for Refusing {
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        _: &Request,
        _: &AtomicBool,
        _: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        Err(self.0.take().expect("nothing is asked after a failed call"))
    }
}

/// The injected world whose launch, or else whose first call, fails as said.
#[allow(clippy::result_large_err)]
fn refusing<'a>(
    site: &'a Site,
    failure: Failure,
    launch: bool,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let unused: Model<'a> = Box::new(|_: &str| Err("replaced by the opener".to_owned()));
        let mut setup = injected(site, delegated, unused);
        let mut failure = Some(failure);
        setup.open = Box::new(
            move |_: &Request, _: &AtomicBool, body: &mut dyn FnMut(&mut dyn Client)| {
                if launch {
                    return Err(failure.take().expect("opened once"));
                }
                body(&mut Refusing(failure.take()));
                Ok(())
            },
        );
        Ok(setup)
    }
}

/// A failure of a launch or of a call keeps its payment and picks the next step.
fn failed_sessions() {
    for (kind, spent, launch, place, next) in [
        (FailureKind::Closed, Spent::No, true, "model", BYPASS),
        (FailureKind::Missing, Spent::No, false, "model", BYPASS),
        (FailureKind::Auth, Spent::No, false, "model", BYPASS),
        (FailureKind::Limited, Spent::No, false, "model", BYPASS),
        (
            FailureKind::Closed,
            Spent::No,
            false,
            "model",
            "check the model",
        ),
        (
            FailureKind::Closed,
            Spent::Unknown,
            true,
            "payment",
            UNKNOWN,
        ),
        (
            FailureKind::Closed,
            Spent::Unknown,
            false,
            "payment",
            UNKNOWN,
        ),
        (FailureKind::Limited, Spent::Yes, true, "model", PAID),
        (FailureKind::Auth, Spent::Yes, false, "model", PAID),
    ] {
        let site = Site::new("eof");
        let cancel = AtomicBool::new(false);
        let mut failure = broken(spent);
        failure.kind = kind;
        let setup = refusing(&site, failure, launch);
        let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        assert!(answer["place"] == place, "{answer}");
        assert!(answer["next"] == next, "{answer}");
        assert!(answer["state"] == "unchanged", "{answer}");
        assert!(answer["attempts"] == 1, "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert_eq!(reason.contains("the call was paid"), spent == Spent::Yes);
        if spent == Spent::No {
            assert!(answer["spent"]["calls"] == 1, "{answer}");
        } else {
            assert!(answer["spent"] == "unknown", "{answer}");
        }
        assert_eq!(site.text(), OLD);
    }
}

/// Nothing is opened for an unready or already cancelled run, nor for a patch.
fn unopened_sessions() {
    for unready in [false, true] {
        let site = Site::new("eof");
        let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
        let inner = counted(&site, &[], &seen, None, None);
        let flag = &cancel;
        let setup = move |delegated: bool| {
            inner(delegated).map(|mut setup| {
                if unready {
                    let exe = std::env::current_exe().unwrap();
                    setup.isolation = Isolation::Client(exe.clone());
                    let words = ["--witness", "not isolated", "0"].map(str::to_owned);
                    setup.witness = (exe, words.to_vec());
                } else {
                    setup.isolation = Isolation::None;
                    setup.warn = Box::new(move |_: &str| flag.store(true, Relaxed));
                }
                setup
            })
        };
        let (answer, code) = execute(&site.task(Mode::Do), &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        let place = if unready { "ready" } else { "cancelled" };
        assert!(answer["place"] == place, "{answer}");
        assert!(answer["attempts"] == 0, "{answer}");
        assert!(answer["spent"]["calls"] == 0, "{answer}");
        assert!(answer["not_run"][0] == "test", "{answer}");
        assert_eq!((seen.borrow().opened, site.text()), (0, OLD.to_owned()));
    }

    let patch =
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";
    let site = Site::new("eof");
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(&site, &[], &seen, None, None);
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(seen.borrow().opened, 0);
}

#[allow(clippy::result_large_err)]
fn injected<'a>(site: &Site, delegated: bool, model: Model<'a>) -> Setup<'a> {
    let lock = site.temp.path().join(site.inside("lock"));
    let mut client = Injected(model);
    Setup {
        name: delegated.then(|| "fake".to_owned()),
        open: Box::new(
            move |_: &Request, _: &AtomicBool, body: &mut dyn FnMut(&mut dyn Client)| {
                body(&mut client);
                Ok(())
            },
        ),
        patience: Patience::default(),
        isolation: Isolation::Host,
        folder: open_fleeting(&lock).unwrap(),
        folders: vec![runner().1],
        witness: (PathBuf::new(), Vec::new()),
        warn: Box::new(|_: &str| {}),
    }
}

pub(crate) fn arguments(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn grammar() {
    let read = |list: &[&str]| parse(&arguments(list));
    assert!(matches!(read(&[]), Ok(Command::Help)));
    assert!(matches!(read(&["--help"]), Ok(Command::Help)));
    assert!(matches!(read(&["isolated"]), Ok(Command::Isolated)));
    let full = [
        "do",
        "fix it",
        "--files",
        " ./a.js  src\\b.js ",
        "--project",
        "dir",
        "--files",
        ".\\c.js",
    ];
    let Ok(Command::Run(task)) = read(&full) else {
        panic!("do is a command");
    };
    assert!(matches!(task.mode, Mode::Do));
    assert_eq!(task.request, "fix it");
    assert_eq!(task.files, ["a.js  src/b.js", "c.js"]);
    assert_eq!(task.project, PathBuf::from("dir"));
    let spaced = ["do", "fix", "--files", "a.rs", ".\\src\\bin\\Мой файл.rs"];
    let Ok(Command::Run(task)) = read(&spaced) else {
        panic!("do accepts separate UTF-8 arguments");
    };
    assert_eq!(task.files, ["a.rs", "src/bin/Мой файл.rs"]);
    let Ok(Command::Run(task)) = read(&["do", "--", "-q"]) else {
        panic!("do is a command");
    };
    assert_eq!(task.request, "-q");
    assert!(task.files.is_empty());
    assert_eq!(task.project, PathBuf::from("."));

    let process = Process {
        variables: Vec::new(),
        program: PathBuf::new(),
        temporary: PathBuf::new(),
    };
    let cancel = AtomicBool::new(false);
    let run = |list: &[&str]| {
        let list = arguments(list);
        start(&list, &process, &mut "".as_bytes(), &cancel)
    };
    let (help, code) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(help.starts_with("zodchi-community"));
    assert!(help.contains("[--files src/a.js src/b.js]"), "{help}");
    let order = "the files to change first, then the files to read";
    assert!(help.contains(order), "{help}");
    let mut commands: Vec<_> = help
        .lines()
        .filter_map(|line| {
            let command = line.strip_prefix("  ")?;
            if command.starts_with(' ') {
                return None;
            }
            command.split_whitespace().next()
        })
        .collect();
    commands.dedup(); // init has separate usage lines for setup and review.
    assert_eq!(
        commands,
        ["do", "patch", "init", "models", "install", "demo", "isolated"]
    );
    for gone in ["show", "apply", "--words"] {
        assert!(!help.contains(gone), "{help}");
    }
    let wrong: &[&[&str]] = &[
        &["go"],
        &["do"],
        &["do", "q", "--fast"],
        &["do", "-q"],
        &["do", "q", "--words", "a"],
        &["do", "q", "--files"],
        &["do", "q", "--files", "  "],
        &["do", "q", "--files", "./"],
        &["do", "q", "--files", "a", "./"],
        &["do", "q", "--files", "a", ""],
        &["do", "q", "--files", "a", "-q"],
        &["do", "q", "--files", "--project", "dir"],
        &["do", "q", "--project", ""],
        &["do", "  "],
        &["apply", "base", "q"],
        &["show", "q"],
        &["patch", "--files", "a.txt"],
        &["isolated", "x"],
    ];
    for list in wrong {
        let (answer, code) = run(list);
        assert_eq!(code, 2, "{list:?}");
        let head = concat!(
            r#"{"next":"see zodchi-community --help","ok":false,"state":"unchanged","#,
            r#""place":"command line","reason":"#,
        );
        assert!(answer.starts_with(head), "{list:?}: {answer}");
        assert!(!answer.contains(r#""say":"#), "{answer}");
    }
    listed();
    misordered(run);
}

fn demo() {
    let process = Process {
        variables: Vec::new(),
        program: PathBuf::new(),
        temporary: PathBuf::new(),
    };
    let cancel = AtomicBool::new(false);
    let run = |list: &[&str]| start(&arguments(list), &process, &mut "".as_bytes(), &cancel);
    let (text, code) = run(&["demo"]);
    assert_eq!(code, 0, "{text}");
    let answer = text.parse().expect("demo returns JSON");
    assert_eq!(printed(&answer), text);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["rejected"], 374);
    assert_eq!(answer["reason"], "VALUE must be 375 with LIMIT=3 unchanged");
    assert_eq!(answer["restored"], true);
    assert_eq!(answer["accepted"], 375);
    assert_eq!(answer["final"], "VALUE=375\nLIMIT=3\n");
    assert_eq!(answer["model_calls"], 0);
    let (help, code) = run(&["--help"]);
    assert_eq!(code, 0);
    assert!(help.contains("  demo\n"), "{help}");
    assert!(
        help.contains("offline") && help.contains("rollback"),
        "{help}"
    );
    assert!(help.contains("successful edit"), "{help}");
    assert_eq!(run(&["demo", "extra"]).1, 2);
    assert_eq!(run(&["demo", "--project", "dir"]).1, 2);
    assert_eq!(run(&["demo", "--help"]).1, 2);
}

/// Names without quotes, the quoted list and both mixed give one request and one order.
fn listed() {
    let lists: &[&[&str]] = &[
        &["do", "fix it", "--files", "./a.js src\\b.js c.js"],
        &["do", "fix it", "--files", "./a.js", "src\\b.js", "c.js"],
        &["do", "fix it", "--files", "a.js src/b.js", "c.js"],
        &[
            "do", "fix it", "--files", "a.js", "--files", "src/b.js", "c.js",
        ],
        &[
            "do",
            "fix it",
            "--files",
            "a.js",
            "src/b.js c.js",
            "--project",
            "dir",
        ],
    ];
    let groups: &[&[&str]] = &[
        &["a.js src/b.js c.js"],
        &["a.js", "src/b.js", "c.js"],
        &["a.js src/b.js", "c.js"],
        &["a.js", "src/b.js", "c.js"],
        &["a.js", "src/b.js c.js"],
    ];
    for (list, &expected) in lists.iter().zip(groups) {
        let Ok(Command::Run(task)) = parse(&arguments(list)) else {
            panic!("do is a command: {list:?}");
        };
        assert_eq!(task.request, "fix it", "{list:?}");
        assert_eq!(task.files, expected, "{list:?}");
        let project = if list.contains(&"--project") {
            "dir"
        } else {
            "."
        };
        assert_eq!(task.project, PathBuf::from(project), "{list:?}");
    }
}

/// The request is one argument before --files; the next step says what to change.
fn misordered(run: impl Fn(&[&str]) -> (String, u8)) {
    let order = r#"do \"REQUEST\" --files src/a.js src/b.js"#;
    let quotes = "put the whole request in one pair of quotes";
    let lists: &[(&[&str], &str)] = &[
        (&["do", "--files", "a.js", "b.js"], order),
        (
            &["do", "--files", "a.js", "--project", "dir", "fix it"],
            order,
        ),
        (&["do", "--files", "a.js", "--", "-q"], order),
        (&["do", "fix", "it", "--files", "a.js"], quotes),
        (&["do", "q", "--files", "a.js", "--", "b"], quotes),
        (&["do", "a", "b"], quotes),
    ];
    for &(list, next) in lists {
        assert!(parse(&arguments(list)).is_err(), "{list:?}");
        let (answer, code) = run(list);
        assert_eq!(code, 2, "{list:?}");
        let place = r#""place":"command line","reason":"#;
        let head = format!(r#"{{"next":"{next}","ok":false,"state":"unchanged",{place}"#);
        assert!(answer.starts_with(&head), "{list:?}: {answer}");
        assert!(!answer.contains('\n'), "{answer}");
    }
}

/// A failed do gives its placed edit back as a draft, or says why it cannot.
fn drafts() {
    // Malformed answers after a placed edit do not take it away.
    let site = Site::new("loud");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let setup = scripted(&site, &[EDIT, "nonsense", STRANGE], &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(asked.get(), 3);
    assert_eq!(site.text(), OLD);
    assert!(answer["draft"] == EDIT_DRAFT, "{answer}");
    assert!(answer.get("draft_omitted").is_none(), "{answer}");
    let next = format!("the attempts ran out: {DRAFTED}");
    assert!(answer["next"] == next, "{answer}");

    // Assembled at run time so that no scanner finds a secret in this source.
    let body = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
    let held =
        format!(r#"{{"edits":[{{"file":"a.txt","start":1,"end":1,"lines":["ghp_{body}"]}}]}}"#);
    let replies = [held.as_str(), held.as_str()];
    let site = Site::new("loud");
    let asked = Cell::new(0);
    let setup = scripted(&site, &replies, &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(site.text(), OLD);
    assert!(answer["place"] == "repeat", "{answer}");
    assert!(answer["next"] == OWN, "{answer}");
    let omitted = "the draft holds a secret";
    assert!(answer["draft_omitted"] == omitted, "{answer}");
    assert!(answer.get("draft").is_none(), "{answer}");
    assert!(!printed(&answer).contains(body), "{answer}");
}

/// The printed answer of a passed run starts with the whole next step, then ok and state.
pub(crate) fn applied(raw: &str) {
    let head = format!(r#"{{"next":"{APPLIED}","ok":true,"state":"changed","#);
    assert!(raw.starts_with(&head), "{raw}");
}

/// Preserve literal and legacy arguments until the project can resolve them.
fn spaces() {
    let site = foldered();
    for name in ["my file.js", "my", "file.js"] {
        site.put(&format!("project/src/{name}"), OLD);
    }
    let project = site.task(Mode::Do).project;
    let project = project.to_str().unwrap();
    let files = |list: &[&str]| {
        // The project stands last, as a caller may write it.
        let mut given = vec!["do", "retry", "--files"];
        given.extend(list);
        given.extend(["--project", project]);
        let Ok(Command::Run(task)) = parse(&arguments(&given)) else {
            panic!("do is a command: {list:?}");
        };
        task.files
    };
    assert_eq!(files(&["src/my file.js"]), ["src/my file.js"]);
    assert_eq!(files(&[".\\src\\my file.js "]), ["src/my file.js"]);
    assert_eq!(files(&["src/my src/file.js"]), ["src/my src/file.js"]);
    assert_eq!(
        files(&["a.txt", "src/my file.js", "src/my  src/b.txt"]),
        ["a.txt", "src/my file.js", "src/my  src/b.txt"]
    );
    assert_eq!(files(&["no such.js"]), ["no such.js"]);
    assert_eq!(files(&["../out side.js"]), ["../out side.js"]);
    let mut task = site.task(Mode::Do);
    task.files = files(&["src/my file.js", "src/my src/file.js"]);
    let edit = EDIT.replace("a.txt", "src/my file.js");
    let replies = [edit.as_str()];
    let prompts = RefCell::new(Vec::new());
    let setup = recorded(&site, &replies, &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &AtomicBool::new(false), setup);
    assert_eq!(code, 0, "{answer}");
    for path in ["src/my file.js", "src/my", "src/file.js"] {
        assert!(prompts.borrow()[0].contains(&format!(
            "=== {path}
"
        )));
    }
    assert_eq!(site.read("src/my file.js"), NEW);
    assert_eq!(site.read("src/my"), OLD);
    assert_eq!(site.read("src/file.js"), OLD);
    cleared(&site, &["my file.js", "my", "file.js", "b.txt"]);
}

/// Without --files the only profile sends all its files whole, whatever the request says.
fn does() {
    let site = Site::new("eof");
    site.allow("site", &["a.txt", "b.txt"], "");
    site.put("project/b.txt", "volume\nmute\n");
    let (prompts, cancel) = (RefCell::new(Vec::new()), AtomicBool::new(false));
    let mut task = site.task(Mode::Do);
    task.request = "quantum teleport".to_owned();
    let setup = recorded(&site, &[EDIT], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    let prompts = prompts.borrow();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].starts_with("Task:\nquantum teleport\n"));
    let whole = "=== a.txt\n1|retry a\n2|keep\n=== b.txt\n1|volume\n2|mute\n";
    assert!(prompts[0].ends_with(whole), "{}", prompts[0]);
    assert!(answer["ok"] == true);
    assert!(answer["route"] == "delegated");
    assert!(answer["model"] == "fake");
    assert!(answer["attempts"] == 1);
    assert!(answer["spent"]["calls"] == 1);
    assert!(answer["not_run"].as_array().unwrap().is_empty());
    assert!(answer["files"][0]["path"] == "a.txt");
    assert!(answer["files"][0]["added"] == 1);
    assert!(answer["files"][0]["removed"] == 1);
    assert!(answer["checks"][0] == "test");
    assert!(answer["isolation"] == "host");
    let diff = answer["diff"].as_str().unwrap();
    assert!(diff.contains("-retry a\n+fixed"), "{diff}");
    assert!(answer["next"] == APPLIED, "{answer}");
    assert!(answer["state"] == "changed", "{answer}");
    assert!(answer.get("draft").is_none(), "{answer}");
    assert!(answer.get("draft_omitted").is_none(), "{answer}");
    let raw = printed(&answer);
    applied(&raw);
    assert!(!raw.contains(r#""say":"#) && !raw.contains('\n'), "{raw}");
}

/// --files limits the request; an answer with files ends it and tells what to send next.
fn limited() {
    let site = Site::new("eof");
    let exact = "a.rs b.rs";
    site.allow("site", &["a.rs", "b.rs"], r#","folders":["."]"#);
    site.put("project/a.rs", OLD);
    site.put("project/b.rs", OLD);
    let cancel = AtomicBool::new(false);
    for files in [vec![exact], vec!["a.rs", "b.rs"]] {
        let task = requested(&site, &files);
        let prompts = RefCell::new(Vec::new());
        let edit = EDIT.replace("a.txt", "a.rs");
        let replies = [edit.as_str()];
        let setup = recorded(&site, &replies, &prompts);
        let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 0, "{answer}");
        for name in ["a.rs", "b.rs"] {
            assert!(prompts.borrow()[0].contains(&format!("=== {name}\n")));
        }
        site.put("project/a.rs", OLD);
    }
    site.put("project/a.rs b.rs", OLD);
    let task = requested(&site, &[exact]);
    let prompts = RefCell::new(Vec::new());
    let edit = EDIT.replace("a.txt", exact);
    let replies = [edit.as_str()];
    let setup = recorded(&site, &replies, &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert!(prompts.borrow()[0].contains("=== a.rs b.rs\n"));
    assert_eq!(site.read(exact), NEW);
    let held = format!("HIDDEN {}\n", crate::run::token());
    for (name, text) in [
        (exact, held.as_str()),
        (exact, "HIDDEN\n"),
        ("../a.rs", OLD),
    ] {
        site.put("project/a.rs b.rs", text);
        if text == "HIDDEN\n" {
            site.put(
                "project/zodchi.rules.json",
                r#"{"protected":["a.rs b.rs"]}"#,
            );
        }
        let task = requested(&site, &[name]);
        let prompts = RefCell::new(Vec::new());
        let setup = recorded(&site, &[EDIT], &prompts);
        let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
        assert_ne!(code, 0, "{answer}");
        assert!(prompts.borrow().is_empty());
        assert!(!printed(&answer).contains("HIDDEN"));
        assert_eq!(site.read(exact), text);
        assert_eq!(site.read("a.rs"), OLD);
        assert_eq!(site.read("b.rs"), OLD);
        assert_eq!(site.text(), OLD);
    }

    let site = Site::new("eof");
    site.allow("site", &["a.txt", "b.txt", "c.txt"], "");
    site.put("project/b.txt", "volume\n");
    site.put("project/c.txt", "mute\n");
    let (prompts, cancel) = (RefCell::new(Vec::new()), AtomicBool::new(false));
    let mut task = site.task(Mode::Do);
    task.files = vec!["a.txt".to_owned()];
    let setup = recorded(&site, &[MORE, EDIT], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(site.text(), OLD);
    assert_eq!(site.read("c.txt"), "mute\n");
    let prompts = prompts.borrow();
    assert_eq!(prompts.len(), 1);
    let first = "=== a.txt\n1|retry a\n2|keep\nNot shown: b.txt, c.txt\n";
    assert!(prompts[0].ends_with(first), "{}", prompts[0]);
    assert!(answer["ok"] == false);
    assert!(answer["place"] == "files", "{answer}");
    let reason = "the model needs files that it was not shown: c.txt, docs/d.txt";
    assert!(answer["reason"] == reason, "{answer}");
    let next = "run do again with --files a.txt c.txt docs/d.txt";
    assert!(answer["next"] == next, "{answer}");
    assert!(answer["attempts"] == 1);
    assert!(answer["spent"]["calls"] == 1);
    assert!(answer["not_run"][0] == "test");
    assert!(answer["state"] == "unchanged");
    // The fields of a refusal come first.
    let head = concat!(
        r#"{"next":"run do again with --files a.txt c.txt docs/d.txt","ok":false,"#,
        r#""state":"unchanged","place":"files","reason":"the model needs files "#,
    );
    let raw = printed(&answer);
    assert!(raw.starts_with(head), "{raw}");
}

fn oversized() {
    let site = Site::new("eof");
    site.allow("site", &["a.txt", "big.txt"], "");
    let big = "x\n".repeat(100_000);
    site.put("project/big.txt", &big);
    let cancel = AtomicBool::new(false);
    let mut task = site.task(Mode::Do);
    task.files = vec!["a.txt".to_owned(), "big.txt".to_owned()];
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("an oversized request needs no setup")
    });
    assert_eq!(code, 1);
    assert!(answer["place"] == "files", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    let listed = "largest files: big.txt 196 KB, a.txt 1 KB";
    assert!(reason.contains(listed), "{reason}");
    let limit = "thousand tokens, at most 217 thousand fit gpt-6.1-terra (window: built-in)";
    assert!(reason.contains(limit), "{reason}");
    assert!(answer["attempts"] == 0, "{answer}");
    assert!(answer["not_run"][0] == "test", "{answer}");
    let next = "run do again with --files and only the files that the change needs";
    assert!(answer["next"] == next, "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    assert_eq!(site.text(), OLD);
    assert_eq!(site.read("big.txt"), big);
}

/// A process whose settings of the user are in the `user` folder of the site.
fn configured(site: &Site, extra: &[(&str, &str)]) -> Process {
    let user = site.temp.path().join(site.inside("user"));
    let mut variables: Vec<(OsString, OsString)> = extra
        .iter()
        .map(|&(name, value)| (name.into(), value.into()))
        .collect();
    for name in ["CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
        variables.push((name.into(), user.clone().into_os_string()));
    }
    Process {
        variables,
        program: PathBuf::new(),
        temporary: PathBuf::new(),
    }
}

/// The place and reason of a refusal that comes before any setup.
fn stopped(task: &Task, process: &Process) -> String {
    let cancel = AtomicBool::new(false);
    let (answer, code) = execute_in(task, process, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("a refusal before any call needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    assert!(answer["attempts"] == 0, "{answer}");
    assert!(answer["spent"]["calls"] == 0, "{answer}");
    let place = answer["place"].as_str().unwrap();
    format!("{place}: {}", answer["reason"].as_str().unwrap())
}

/// The model, its window and both preflights as the command wires them.
fn windows() {
    let site = Site::new("eof");
    let user = site.temp.path().join(site.inside("user"));
    let process = configured(&site, &[]);
    let cancel = AtomicBool::new(false);
    let mut task = site.task(Mode::Do);
    task.request = "retry ".repeat(2_000);
    let asked = Cell::new(0);
    let setup = scripted(&site, &[EDIT], &asked);
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(asked.get(), 1);

    site.put("project/a.txt", OLD);
    site.put("user/config.toml", "model_context_window = 5_000\n");
    task.files = vec!["a.txt".to_owned()];
    let reason = stopped(&task, &process);
    let config = user.join("config.toml");
    let source = format!("fit gpt-6.1-terra (window: {})", config.display());
    assert!(
        reason.starts_with("files: the request is about "),
        "{reason}"
    );
    let amounts = " thousand tokens, at most 4 thousand ";
    assert!(reason.contains(amounts), "{reason}");
    assert!(reason.contains(&source), "{reason}");
    assert_eq!(site.text(), OLD);

    // The first request fits the lowered window, the correction of a long answer does not.
    task.request = "retry".to_owned();
    let long = "no ".repeat(10_000);
    let replies = [long.as_str(), EDIT];
    let asked = Cell::new(0);
    let setup = scripted(&site, &replies, &asked);
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(asked.get(), 1);
    assert_eq!(site.text(), OLD);
    assert!(answer["place"] == "files", "{answer}");
    assert!(answer["reason"].as_str().unwrap().contains(&source));
    assert!(answer["attempts"] == 1);
    assert!(answer["spent"]["calls"] == 1);
    assert!(answer["state"] == "unchanged");

    let settings = r#"{"modelSettings":{"claude-sonnet-5-6":{"autoCompactWindow":300}}}"#;
    site.put("user/settings.json", settings);
    let inside = configured(&site, &[("CLAUDECODE", "1")]);
    let reason = stopped(&task, &inside);
    let settings = user.join("settings.json");
    let claude = format!("fit claude-sonnet-5-6 (window: {})", settings.display());
    assert!(reason.contains(&claude), "{reason}");

    // A stronger file that is not sent does not count.
    site.allow("site", &["a.js", "b.bsl"], "");
    site.put("project/a.js", OLD);
    site.put("project/b.bsl", "volume\n");
    site.put("user/config.toml", "model_context_window = 300\n");
    task.files = vec!["a.js".to_owned()];
    let reason = stopped(&task, &process);
    assert!(reason.contains("fit gpt-6.1-terra (window: "), "{reason}");
    task.files.push("b.bsl".to_owned());
    let reason = stopped(&task, &process);
    assert!(reason.contains("fit gpt-6.3-astra (window: "), "{reason}");

    // Another host, such as FreeHand, asks Claude when Codex is not installed.
    let program = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let path = user.to_str().unwrap();
    let hosted = configured(&site, &[("FREEHAND_SESSION", path), ("PATH", path)]);
    assert!(stopped(&task, &hosted).contains("fit gpt-6.3-astra "));
    site.put(&format!("user/{program}"), "program");
    let reason = stopped(&task, &hosted);
    assert!(reason.contains(&claude), "{reason}");

    // patch chooses no model and reads no window.
    let invalid = configured(&site, &[("ZODCHI_COMMUNITY_MODEL", "nonsense")]);
    let reason = stopped(&task, &invalid);
    assert!(reason.starts_with("model: "), "{reason}");
    let patch =
        "*** Begin Patch\n*** Update File: a.js\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";
    let asked = Cell::new(0);
    let setup = scripted(&site, &[], &asked);
    let task = site.task(Mode::Patch);
    let (answer, code) = execute_in(&task, &invalid, &mut patch.as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert!(answer["route"] == "direct", "{answer}");
    assert_eq!(site.read("a.js"), NEW);
    assert_eq!(asked.get(), 0);
}

/// The estimate of the first request with `text` as a.js beside the a.txt of a new site.
fn first_estimate(claude_code: Option<&str>, text: &str) -> usize {
    let files = [("a.js", text), ("a.txt", OLD)];
    let prepared = prepare("retry", &[], &files).unwrap();
    let chosen = choice(None, claude_code, &["a.js"]).unwrap();
    estimate(&built(&chosen, &prepared.text, 0).unwrap())
}

/// A text of a.js with which the first request is above the budget of `measure`.
fn outgrowing(claude_code: Option<&str>, measure: usize) -> String {
    // Later line numbers are longer, so the whole costs at least as much per block.
    let block = "retry the call and keep the rest of the line\n".repeat(200);
    let none = first_estimate(claude_code, "");
    let one = first_estimate(claude_code, &block);
    let big = block.repeat((budget(measure) - none) / (one - none) + 1);
    assert!(first_estimate(claude_code, &big) > budget(measure));
    big
}

/// A run that passes with one question: the model and window that it reached and the reason
/// that its answer tells.
fn first_ran(site: &Site, task: &Task, process: &Process) -> (String, usize, Option<String>) {
    site.put("project/a.txt", OLD);
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(site, &[EDIT], &seen, None, None);
    let (answer, code) = execute_in(task, process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let reason = answer.get("model_reason");
    let reason = reason.map(|reason| reason.as_str().unwrap().to_owned());
    let mut reached = seen.into_inner().reached;
    assert_eq!(reached.len(), 1);
    let (model, tokens) = reached.remove(0);
    (model, tokens, reason)
}

/// The next step of a refusal that comes before any setup and tells of no other model.
fn advised(task: &Task, process: &Process) -> String {
    let cancel = AtomicBool::new(false);
    let (answer, code) = execute_in(task, process, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("a refusal before any call needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    assert!(answer.get("model_reason").is_none(), "{answer}");
    answer["next"].as_str().unwrap().to_owned()
}

/// Hit the exact input budget of the default routing measure, framing included.
/// Five more bytes in an existing line cost two tokens, independent of rounding.
fn at_budget(tokens: usize) -> String {
    let mut text = String::from("// retry ");
    let blocks = (tokens - first_estimate(None, &text)) / 2;
    text.push_str(&"hold ".repeat(blocks));
    for _ in 0..3 {
        if first_estimate(None, &text) == tokens {
            break;
        }
        text.push('x');
    }
    assert_eq!(first_estimate(None, &text), tokens);
    text
}

/// Named files step up directly. The same files without names must first
/// incur exactly one search, not a speculative edit by the small model.
fn routing_edge() {
    assert_eq!(budget(SMALL), 80_000);
    let found = r#"{"files":["a.js","a.txt"],"words":["retry","hold","keep"]}"#;
    for (client, simple, wider) in [
        ("", "codex:gpt-6-luna:high", "codex:gpt-6.1-terra:medium"),
        (
            "1",
            "claude:claude-haiku-5-5:medium",
            "claude:claude-sonnet-5-6:low",
        ),
    ] {
        let site = Site::new("eof");
        site.allow("site", &["a.js", "a.txt"], "");
        let process = configured(&site, &[("CLAUDECODE", client)]);
        for tokens in [79_999, 80_000, 80_001] {
            let text = at_budget(tokens);
            assert_eq!(first_estimate(Some(client), &text), tokens);
            site.put("project/a.js", &text);
            for named in [false, true] {
                site.put("project/a.txt", OLD);
                let mut task = site.task(Mode::Do);
                if named {
                    task.files = vec!["a.txt".into(), "a.js".into()];
                }
                let over = tokens > 80_000;
                let search = !named && over;
                let replies = if search { &[found, EDIT][..] } else { &[EDIT] };
                let seen = RefCell::new(Seen::default());
                let setup = counted(&site, replies, &seen, None, None);
                let cancel = AtomicBool::new(false);
                let (answer, code) =
                    execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
                assert_eq!(code, 0, "{answer}");
                let seen = seen.into_inner();
                let model = if over { wider } else { simple };
                assert_eq!(seen.searched, usize::from(search));
                assert_eq!(seen.reached.len(), replies.len());
                assert_eq!(seen.reached[0].0, if search { simple } else { model });
                assert_eq!(seen.reached.last().unwrap().0, model);
                // The injected setup labels itself "fake". After a search the
                // command supplies the final label as well as the search label.
                if search {
                    assert_eq!(answer["found"]["model"], simple);
                    assert_eq!(answer["model"], model);
                }
                assert_eq!(answer.get("model_reason").is_some(), over);
                assert_eq!(answer["spent"]["calls"], replies.len());
                assert_eq!(answer["attempts"], 1);
                assert_eq!(site.text(), NEW);
                assert_eq!(site.read("a.js"), text);
            }
        }
    }
}

/// The opening measure is not a conversation cap. After a malformed reply
/// the correction must still fit the original model's own window.
fn return_window() {
    let site = Site::new("eof");
    site.allow("site", &["a.js", "a.txt"], "");
    site.put("project/a.js", &at_budget(80_000));
    let long = "not JSON ".repeat(5_000);
    let replies = [long.as_str(), EDIT];
    for (client, model, calls) in [
        ("", "codex:gpt-6-luna:high", 2),
        ("1", "claude:claude-haiku-5-5:medium", 1),
    ] {
        site.put("project/a.txt", OLD);
        let task = site.task(Mode::Do);
        let process = configured(&site, &[("CLAUDECODE", client)]);
        let seen = RefCell::new(Seen::default());
        let setup = counted(&site, &replies, &seen, None, None);
        let cancel = AtomicBool::new(false);
        let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
        let seen = seen.into_inner();
        assert_eq!(seen.opened, 1);
        assert_eq!(seen.reached.len(), calls);
        assert!(seen.reached.iter().all(|(name, _)| name == model));
        assert_eq!(answer["spent"]["calls"], calls);
        assert_eq!(answer["attempts"], calls);
        if calls == 1 {
            assert_eq!(code, 1, "{answer}");
            assert_eq!(answer["place"], "files");
            assert!(answer["reason"]
                .as_str()
                .unwrap()
                .contains("at most 80 thousand"));
            assert_eq!(site.text(), OLD);
        } else {
            assert_eq!(code, 0, "{answer}");
            assert_eq!(site.text(), NEW);
        }
    }
}

/// The default Luna gives way to Terra only when the named files are above its limit.
fn luna() {
    const LUNA: &str = "codex:gpt-6-luna:high";
    const TERRA: &str = "codex:gpt-6.1-terra:medium";
    let why = "The files do not fit Luna's limit.";
    let site = Site::new("eof");
    site.allow("site", &["a.js", "a.txt"], "");
    site.put("project/a.js", OLD);
    let outside = configured(&site, &[]);
    let variable = configured(&site, &[("ZODCHI_COMMUNITY_MODEL", LUNA)]);
    let own = window("codex", "gpt-6-luna");
    let wide = window("codex", "gpt-6.1-terra");
    let measure = own.min(SMALL);
    let mut task = site.task(Mode::Do);
    let kept = (LUNA.to_owned(), own, None);
    assert_eq!(first_ran(&site, &task, &outside), kept);

    // Above the limit, yet within the own window of Luna and that of Terra.
    let big = outgrowing(None, measure);
    let estimate = first_estimate(None, &big);
    assert!(estimate <= budget(own) && estimate <= budget(wide));
    site.put("project/a.js", &big);
    site.put("project/a.txt", OLD);
    assert_eq!(first_ran(&site, &task, &variable), kept);
    task.files = vec!["a.txt".to_owned(), "a.js".to_owned()];
    let widened = (TERRA.to_owned(), wide, Some(why.to_owned()));
    assert_eq!(first_ran(&site, &task, &outside), widened);

    // A lower window of the settings is the measure and is named as its source.
    site.put("project/a.js", OLD);
    site.put("project/a.txt", OLD);
    site.put("user/config.toml", "model_context_window = 5_000\n");
    task.request = "retry ".repeat(2_000);
    let user = site.temp.path().join(site.inside("user"));
    let source = user.join("config.toml").display().to_string();
    let fit = |model: &str| format!("at most 4 thousand fit {model} (window: {source})");
    let reason = stopped(&task, &outside);
    assert!(reason.contains(&fit("gpt-6.1-terra")), "{reason}");
    let reason = stopped(&task, &variable);
    assert!(reason.contains(&fit("gpt-6-luna")), "{reason}");
    task.files.clear();
    let reason = stopped(&task, &outside);
    assert!(reason.contains(&fit("gpt-6-luna")), "{reason}");
    assert_eq!(advised(&task, &outside), SEARCH);
}

/// The default Haiku gives way to Sonnet only when the named files are above its measure.
fn haiku() {
    const HAIKU: &str = "claude:claude-haiku-5-5:medium";
    const SONNET: &str = "claude:claude-sonnet-5-6:low";
    let why = "The files do not fit Haiku's window.";
    let widened = |tokens| (SONNET.to_owned(), tokens, Some(why.to_owned()));
    let site = Site::new("eof");
    site.allow("site", &["a.js", "a.txt"], "");
    site.put("project/a.js", OLD);
    let inside = configured(&site, &[("CLAUDECODE", "1")]);
    let small = window("claude", "claude-haiku-5-5");
    let wide = window("claude", "claude-sonnet-5-6");
    let mut task = site.task(Mode::Do);
    let kept = (HAIKU.to_owned(), small, None);
    assert_eq!(first_ran(&site, &task, &inside), kept);

    let big = outgrowing(Some("1"), small.min(SMALL));
    assert!(first_estimate(Some("1"), &big) <= budget(wide));
    site.put("project/a.js", &big);
    task.files = vec!["a.txt".to_owned(), "a.js".to_owned()];
    assert_eq!(first_ran(&site, &task, &inside), widened(wide));

    // A lowered window of Haiku has the same effect; Sonnet keeps its own setting.
    site.put("project/a.js", OLD);
    task.request = "retry ".repeat(2_000);
    let lowered = r#"{"modelSettings":{"claude-haiku-5-5":{"autoCompactWindow":5000},"claude-sonnet-5-6":{"autoCompactWindow":50000}}}"#;
    site.put("user/settings.json", lowered);
    assert_eq!(first_ran(&site, &task, &inside), widened(50_000));
    let luna = window("codex", "gpt-6-luna");
    let outside = configured(&site, &[]);
    let kept = ("codex:gpt-6-luna:high".to_owned(), luna, None);
    assert_eq!(first_ran(&site, &task, &outside), kept);

    // Above both windows the last tried is named; a model of the variable is not replaced.
    let lowered = r#"{"modelSettings":{"claude-haiku-5-5":{"autoCompactWindow":300},"claude-sonnet-5-6":{"autoCompactWindow":400}}}"#;
    site.put("user/settings.json", lowered);
    site.put("project/a.txt", OLD);
    let user = site.temp.path().join(site.inside("user"));
    let source = user.join("settings.json").display().to_string();
    let reason = stopped(&task, &inside);
    let fit = format!("fit claude-sonnet-5-6 (window: {source})");
    assert!(reason.contains(&fit), "{reason}");
    let variables = [("CLAUDECODE", "1"), ("ZODCHI_COMMUNITY_MODEL", HAIKU)];
    let reason = stopped(&task, &configured(&site, &variables));
    let fit = format!("fit claude-haiku-5-5 (window: {source})");
    assert!(reason.contains(&fit), "{reason}");
    // Without --files even the question of the search does not fit it.
    task.files.clear();
    assert_eq!(advised(&task, &configured(&site, &variables)), SEARCH);

    // A correction that no longer fits does not change the model of the conversation.
    let lowered = r#"{"modelSettings":{"claude-haiku-5-5":{"autoCompactWindow":5000}}}"#;
    site.put("user/settings.json", lowered);
    task.request = "retry".to_owned();
    let long = "no ".repeat(10_000);
    let replies = [long.as_str(), EDIT];
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(&site, &replies, &seen, None, None);
    let (answer, code) = execute_in(&task, &inside, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert!(answer["place"] == "files", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(
        reason.contains("fit claude-haiku-5-5 (window: "),
        "{reason}"
    );
    assert!(answer["attempts"] == 1, "{answer}");
    assert!(answer.get("model_reason").is_none(), "{answer}");
    assert_eq!(seen.into_inner().reached, [(HAIKU.to_owned(), 5_000)]);
    assert_eq!(site.text(), OLD);
}

/// The injected world in the given isolation. Its sink records every warning and may then
/// cancel the run; its model expects the warning before the first question.
fn sinking<'a>(
    site: &'a Site,
    isolation: Isolation,
    asked: &'a Cell<usize>,
    lines: &'a RefCell<Vec<String>>,
    stop: Option<&'a AtomicBool>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let bare = isolation == Isolation::None;
        let model: Model<'a> = Box::new(move |_: &str| {
            assert_eq!(lines.borrow().len(), usize::from(bare));
            let turn = asked.replace(asked.get() + 1);
            Ok(reply(&[EDIT, OTHER, EDIT], turn))
        });
        let mut setup = injected(site, delegated, model);
        setup.isolation = isolation;
        setup.warn = Box::new(move |line: &str| {
            lines.borrow_mut().push(line.to_owned());
            if let Some(cancel) = stop {
                cancel.store(true, Relaxed);
            }
        });
        Ok(setup)
    }
}

/// Without a sandbox do and patch warn once and say so; with one they are silent.
fn warning() {
    let patch =
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";
    for (child, isolation) in [
        ("eof", Isolation::None),
        ("loud", Isolation::None),
        ("eof", Isolation::Host),
        ("loud", Isolation::Host),
    ] {
        for patching in [false, true] {
            let mode = if patching { Mode::Patch } else { Mode::Do };
            let site = Site::new(child);
            let (asked, lines) = (Cell::new(0), RefCell::new(Vec::new()));
            let cancel = AtomicBool::new(false);
            let setup = sinking(&site, isolation.clone(), &asked, &lines, None);
            let task = site.task(mode);
            let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
            let passing = child == "eof";
            assert_eq!(code, u8::from(!passing), "{answer}");
            assert!(answer["ok"] == passing, "{answer}");
            // A check that finished with a failure is in neither list.
            let passed = answer["checks"].as_array().unwrap().len();
            assert_eq!(passed, usize::from(passing), "{answer}");
            assert!(answer["not_run"].as_array().unwrap().is_empty(), "{answer}");
            assert_eq!(site.text(), if passing { NEW } else { OLD });
            match (patching, passing) {
                (true, _) => assert_eq!(asked.get(), 0),
                (false, true) => assert_eq!(asked.get(), 1),
                (false, false) => assert!(asked.get() > 1, "{answer}"),
            }
            if isolation == Isolation::None {
                assert_eq!(*lines.borrow(), [WARNING]);
                assert!(answer["isolation"] == "none", "{answer}");
                assert!(answer["warning"] == WARNING, "{answer}");
            } else {
                assert!(lines.borrow().is_empty());
                assert!(answer["isolation"] == "host", "{answer}");
                assert!(answer.get("warning").is_none(), "{answer}");
            }
        }
    }
    // The sink cancels: a check that had started before the warning would be listed.
    let site = Site::new("eof");
    let (asked, lines) = (Cell::new(0), RefCell::new(Vec::new()));
    let cancel = AtomicBool::new(false);
    let setup = sinking(&site, Isolation::None, &asked, &lines, Some(&cancel));
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(*lines.borrow(), [WARNING]);
    assert!(answer["checks"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["not_run"][0] == "test", "{answer}");
    assert_eq!(site.text(), OLD);
}

/// A found client whose witness fails is refused: nothing is asked, run or changed.
fn witness() {
    let patch =
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-retry a\n+fixed\n keep\n*** End Patch\n";
    for patching in [false, true] {
        let mode = if patching { Mode::Patch } else { Mode::Do };
        let site = Site::new("eof");
        let (asked, lines) = (Cell::new(0), RefCell::new(Vec::new()));
        let cancel = AtomicBool::new(false);
        let exe = std::env::current_exe().unwrap();
        let client = Isolation::Client(exe.clone());
        let inner = sinking(&site, client, &asked, &lines, None);
        let setup = move |delegated: bool| {
            inner(delegated).map(|mut setup| {
                let words = ["--witness", "not isolated", "0"].map(str::to_owned);
                setup.witness = (exe, words.to_vec());
                setup
            })
        };
        let task = site.task(mode);
        let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        assert!(answer["place"] == "ready", "{answer}");
        assert!(answer["next"] == "fix what the reason names", "{answer}");
        let reason = answer["reason"].as_str().unwrap();
        assert!(reason.ends_with("Output:\nnot isolated\n"), "{reason}");
        assert!(answer.get("checks").is_none(), "{answer}");
        assert!(answer["attempts"] == 0, "{answer}");
        assert!(answer["not_run"][0] == "test", "{answer}");
        assert!(lines.borrow().is_empty());
        assert_eq!(asked.get(), 0);
        assert_eq!(site.text(), OLD);
    }
    // The command isolated knows nothing of the run without a sandbox.
    let site = Site::new("eof");
    let user = site.temp.path().join(site.inside("user"));
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let process = configured(&site, &[(home, user.to_str().unwrap())]);
    let cancel = AtomicBool::new(false);
    let words = arguments(&["isolated"]);
    let told = start(&words, &process, &mut "".as_bytes(), &cancel);
    assert_eq!(told, ("not isolated".to_owned(), 1));
}

fn profiles() {
    let site = Site::new("eof");
    site.allow("site", &["a.txt"], r#","purpose":"Retry limits""#);
    site.allow("sound", &["b.txt"], r#","purpose":"Sound keys""#);
    site.put("project/b.txt", "volume\n");
    let cancel = AtomicBool::new(false);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("unnamed files need no setup")
    });
    assert_eq!(code, 1);
    assert!(answer["place"] == "files", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    for part in ["site (Retry limits) 1 KB", "sound (Sound keys) 1 KB"] {
        assert!(reason.contains(part), "{reason}");
    }
    let next = "run do again with --files and the files to change";
    assert!(answer["next"] == next, "{answer}");
    // No profile was chosen, so no check is named.
    assert!(answer["attempts"] == 0 && answer["spent"]["calls"] == 0);
    assert!(answer.get("not_run").is_none(), "{answer}");
    assert_eq!(site.text(), OLD);
    assert_eq!(site.read("b.txt"), "volume\n");

    // A file that no profile lists is not enough: one of a profile must be named.
    site.put("project/notes.md", NOTES);
    let mut task = site.task(Mode::Do);
    task.files = vec!["notes.md".to_owned()];
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("no editable file needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    assert!(answer["place"] == "files", "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    for part in [
        "at least one file",
        "site (Retry limits) 1 KB",
        "sound (Sound keys) 1 KB",
    ] {
        assert!(reason.contains(part), "{reason}");
    }
    let next = "run do again with --files and a file to change";
    assert!(answer["next"] == next, "{answer}");

    let bare = Site::new("eof");
    let profile = bare.inside("project/.zodchi/profiles/site.json");
    bare.temp.remove(bare.temp.pin(&profile).unwrap()).unwrap();
    let task = bare.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("a project without a profile needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    let next = "run init and do what its answer says; when nothing can be saved, make the change without zodchi-community";
    assert!(answer["next"] == next, "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
}

/// A file that no profile lists is read, reported and never edited.
fn reading() {
    let site = Site::new("eof");
    site.put("project/notes.md", NOTES);
    let (prompts, cancel) = (RefCell::new(Vec::new()), AtomicBool::new(false));
    let mut task = site.task(Mode::Do);
    task.files = vec!["a.txt".to_owned(), "notes.md".to_owned()];
    let setup = recorded(&site, &[EDIT], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    assert_eq!(site.read("notes.md"), NOTES);
    let shown = concat!(
        "=== a.txt\n1|retry a\n2|keep\n",
        "=== notes.md (for reading only: the profile does not allow to edit it)\n",
        "1|first note\n2|second note\n",
    );
    let rule = concat!(
        "A header with \" (for reading only: \" and a reason ",
        "marks a file that you must not edit."
    );
    let prompts = prompts.borrow();
    assert!(prompts[0].ends_with(shown), "{}", prompts[0]);
    assert!(prompts[0].contains(rule), "{}", prompts[0]);
    assert!(answer["profile"] == "site", "{answer}");
    assert!(answer["read_only"][0] == "notes.md", "{answer}");
    assert!(answer["read_only"][1].is_null(), "{answer}");

    // An allowed edit beside a forbidden one writes nothing either.
    site.put("project/a.txt", OLD);
    let prompts = RefCell::new(Vec::new());
    let setup = recorded(&site, &[MIXED, BLOCKED], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    let prompts = prompts.borrow();
    assert_eq!(prompts.len(), 2);
    let told = "notes.md is for reading only and must not be edited";
    assert!(prompts[1].contains(told), "{}", prompts[1]);
    assert_eq!(site.text(), OLD);
    assert_eq!(site.read("notes.md"), NOTES);
    assert!(answer["ok"] == false);
    assert!(answer["place"] == "answer", "{answer}");
    assert!(answer["checks"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["files"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["profile"] == "site", "{answer}");
    assert!(answer["read_only"][0] == "notes.md", "{answer}");

    // The next list keeps the order of the lead, also with another profile.
    site.allow("other", &["b.txt"], "");
    site.put("project/b.txt", "volume\n");
    task.files = ["b.txt", "notes.md", "a.txt"].map(str::to_owned).to_vec();
    let prompts = RefCell::new(Vec::new());
    let setup = recorded(&site, &[MORE], &prompts);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    let next = "run do again with --files b.txt notes.md a.txt c.txt docs/d.txt";
    assert!(answer["next"] == next, "{answer}");
    assert!(answer["profile"] == "other", "{answer}");
    assert!(answer["read_only"][0] == "a.txt", "{answer}");
    assert!(answer["read_only"][1] == "notes.md", "{answer}");
    guarded();
}

/// A file for reading counts for the secret check and for the model and its window.
fn guarded() {
    let site = Site::new("eof");
    let process = configured(&site, &[]);
    let mut task = site.task(Mode::Do);
    task.files = vec!["a.txt".to_owned(), "notes.md".to_owned()];
    let leak = concat!(
        "-----BEGIN ",
        "PRIVATE KEY-----\n",
        "token = ghp_",
        "0123456789abcdefghijklmnopqrstuvwxyz\n"
    );
    site.put("project/notes.md", leak);
    let reason = stopped(&task, &process);
    assert!(reason.starts_with("notes.md: "), "{reason}");
    assert!(reason.contains("secret"), "{reason}");

    site.put("project/rules.bsl", "volume\n");
    site.put("user/config.toml", "model_context_window = 300\n");
    task.files = vec!["a.txt".to_owned(), "rules.bsl".to_owned()];
    let cancel = AtomicBool::new(false);
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, |_| {
        unreachable!("an oversized request needs no setup")
    });
    assert_eq!(code, 1, "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("fit gpt-6.3-astra (window: "), "{reason}");
    assert!(answer["profile"] == "site", "{answer}");
    assert!(answer["read_only"][0] == "rules.bsl", "{answer}");
}

fn returns() {
    // Old fields are gone and the calls are one sum.
    let site = Site::new("eof");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let replies = ["nonsense", EDIT];
    let setup = scripted(&site, &replies, &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(asked.get(), 2);
    assert_eq!(site.text(), NEW);
    assert!(answer["route"] == "delegated");
    assert!(answer["model"] == "fake");
    assert!(answer["attempts"] == 2, "{answer}");
    let cost = &answer["spent"];
    assert!(cost["calls"] == 2 && cost["input"] == 30, "{answer}");
    assert!(cost["cached"] == 12 && cost["output"] == 5, "{answer}");
    let old = ["first", "returned", "returns", "first_passed"];
    for gone in old.into_iter().chain(["draft", "draft_omitted"]) {
        assert!(answer.get(gone).is_none(), "{answer}");
    }

    // One reply that does not say its cached tokens leaves their sum unknown.
    let site = Site::new("eof");
    let asked = Cell::new(0);
    let setup = silent(&site, &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert!(answer["spent"]["input"] == 30, "{answer}");
    assert!(answer["spent"].get("cached").is_some(), "{answer}");
    assert!(answer["spent"]["cached"].is_null(), "{answer}");

    // Three answers in all: a fourth one, although good, is never asked for.
    let site = Site::new("eof");
    let asked = Cell::new(0);
    let replies = ["nonsense", STRANGE, SAME, EDIT];
    let setup = scripted(&site, &replies, &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert_eq!(asked.get(), 3);
    assert_eq!(site.text(), OLD);
    assert!(answer["reason"] == "the edits change nothing", "{answer}");
    let next = format!("the attempts ran out: {OWN}");
    assert!(answer["next"] == next, "{answer}");
    // No answer was placed, so there is nothing to give back.
    assert!(answer.get("draft").is_none(), "{answer}");
    assert!(answer.get("draft_omitted").is_none(), "{answer}");
    assert!(answer["attempts"] == 3, "{answer}");
    let cost = &answer["spent"];
    assert!(cost["calls"] == 3 && cost["input"] == 60, "{answer}");
    assert!(cost["cached"] == 24 && cost["output"] == 9, "{answer}");
    assert!(answer["not_run"][0] == "test", "{answer}");
}

/// A script whose second reply does not say its cached tokens.
fn silent<'a>(
    site: &'a Site,
    asked: &'a Cell<usize>,
) -> impl FnOnce(bool) -> Result<Setup<'a>, Refusal> + 'a {
    move |delegated| {
        let model: Model<'a> = Box::new(move |_: &str| {
            let turn = asked.replace(asked.get() + 1);
            let mut reply = reply(&["nonsense", EDIT], turn);
            reply.cached = reply.cached.filter(|_| turn == 0);
            Ok(reply)
        });
        Ok(injected(site, delegated, model))
    }
}

/// A failing witness controls its own output, not the recovery advice.
fn witness_advice() {
    let site = Site::new("eof");
    let cancel = AtomicBool::new(false);
    let asked = Cell::new(0);
    let suffix = "Install something or add its folder to PATH.";
    for mode in [Mode::Do, Mode::Patch] {
        let inner = scripted(&site, &[EDIT], &asked);
        let setup = |delegated| {
            let mut setup = inner(delegated)?;
            let exe = std::env::current_exe().unwrap();
            setup.isolation = Isolation::Client(exe.clone());
            setup.witness = (exe, vec!["--raw-witness".to_owned(), suffix.to_owned()]);
            Ok(setup)
        };
        let task = site.task(mode);
        let (answer, code) = execute(&task, &mut EDIT_DRAFT.as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        assert_eq!(answer["place"], "ready", "{answer}");
        assert!(
            answer["reason"].as_str().unwrap().ends_with(suffix),
            "{answer}"
        );
        assert_eq!(answer["next"], "fix what the reason names", "{answer}");
        assert_eq!(answer["attempts"], 0);
        assert_eq!(asked.get(), 0);
        assert_eq!(site.text(), OLD);
    }
}

fn unready() {
    let site = Site::with("zodchi-no-such-program", "eof");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let setup = scripted(&site, &[EDIT], &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1);
    assert!(answer["place"] == "ready", "{answer}");
    assert!(answer["next"] == UNSTARTED, "{answer}");
    assert_eq!(asked.get(), 0);
    assert_eq!(site.text(), OLD);
    assert!(answer["attempts"] == 0, "{answer}");
    for count in ["calls", "input", "cached", "output"] {
        assert!(answer["spent"][count] == 0, "{answer}");
    }
    assert!(answer["not_run"][0] == "test", "{answer}");
}

fn failure() {
    let site = Site::new("loud");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let setup = scripted(&site, &[EDIT, OTHER, EDIT], &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 1);
    assert_eq!(asked.get(), 2);
    assert_eq!(site.text(), OLD);
    assert!(answer["ok"] == false);
    assert!(answer["place"] == "test", "{answer}");
    assert!(!answer["reason"].as_str().unwrap().is_empty());
    assert!(answer["next"] == DRAFTED, "{answer}");
    assert!(answer["state"] == "unchanged", "{answer}");
    let head = format!(r#"{{"next":"{DRAFTED}","ok":false,"state":"unchanged","place":"test","#);
    let raw = printed(&answer);
    assert!(raw.starts_with(&head), "{raw}");
    assert!(answer["attempts"] == 2, "{answer}");
    let cost = &answer["spent"];
    assert!(cost["calls"] == 2 && cost["input"] == 30, "{answer}");
    assert!(cost["output"] == 5, "{answer}");
    assert!(answer["checks"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["not_run"].as_array().unwrap().is_empty(), "{answer}");

    // The draft of the last edit, given to patch as it is, meets the same failure.
    let draft = answer["draft"].as_str().unwrap();
    assert_eq!(draft, OTHER_DRAFT);
    assert!(answer.get("draft_omitted").is_none(), "{answer}");
    let setup = scripted(&site, &[], &asked);
    let task = site.task(Mode::Patch);
    let (direct, code) = execute(&task, &mut draft.as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{direct}");
    assert!(direct["route"] == "direct", "{direct}");
    assert!(direct["place"] == answer["place"], "{direct}");
    assert!(direct["reason"] == answer["reason"], "{direct}");
    assert!(direct["state"] == "unchanged", "{direct}");
    assert!(direct["spent"]["calls"] == 0, "{direct}");
    assert!(direct.get("draft").is_none(), "{direct}");
    assert!(direct.get("draft_omitted").is_none(), "{direct}");
    assert_eq!(asked.get(), 2);
    assert_eq!(site.text(), OLD);

    // A check that its time limit stopped did not finish.
    let site = Site::new("eof");
    site.checks(&[("test", "stall", 1_000)]);
    let setup = scripted(&site, &[], &asked);
    let patch = "*** Update File: a.txt\n-retry a\n+fixed\n";
    let task = site.task(Mode::Patch);
    let (answer, code) = execute(&task, &mut patch.as_bytes(), &cancel, setup);
    assert_eq!(code, 1, "{answer}");
    assert!(answer["place"] == "test", "{answer}");
    assert!(answer["checks"].as_array().unwrap().is_empty(), "{answer}");
    assert!(answer["not_run"][0] == "test", "{answer}");
    assert_eq!(site.text(), OLD);
}

fn bounded() {
    let site = Site::new("eof");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let lines: Vec<String> = (0..80).map(|line| format!("\"new {line}\"")).collect();
    let edit = format!(
        r#"{{"edits":[{{"file":"a.txt","start":1,"end":1,"lines":[{}]}}]}}"#,
        lines.join(",")
    );
    let replies = [edit.as_str()];
    let setup = scripted(&site, &replies, &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    let diff = answer["diff"].as_str().unwrap();
    assert_eq!(diff.lines().count(), 60);
    assert!(diff.lines().last().unwrap().contains("cut"));
    assert!(answer["files"][0]["added"] == 80);
    assert!(answer["files"][0]["removed"] == 1);
}

/// Two distant edits that repeat the lines around them: only the changed lines are told.
fn apart() {
    let site = Site::new("eof");
    let (asked, cancel) = (Cell::new(0), AtomicBool::new(false));
    let steps = "    step();\n".repeat(5);
    let old = [
        ("alpha", "retry a"),
        ("idle", "sleep()"),
        ("omega", "retry b"),
    ]
    .map(|(name, body)| format!("fn {name}() {{\n    {body};\n{steps}}}\n"))
    .concat();
    let new = old
        .replace("    retry a;\n", "    retry twice;\n    wait();\n")
        .replace("    retry b;\n", "    again();\n");
    let diff = concat!(
        "--- a/a.txt\n+++ b/a.txt\n",
        "@@ -2,1 +2,2 @@\n-    retry a;\n+    retry twice;\n+    wait();\n",
        "@@ -18,1 +19,1 @@\n-    retry b;\n+    again();",
    );
    site.put("project/a.txt", &old);
    let setup = scripted(&site, &[TWICE], &asked);
    let task = site.task(Mode::Do);
    let (answer, code) = execute(&task, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), new);
    assert!(answer["diff"] == diff, "{answer}");
    assert!(answer["files"][0]["added"] == 3);
    assert!(answer["files"][0]["removed"] == 2);
    assert_eq!(asked.get(), 1);
}

const FOUND: &str = r#"{"files":["a.txt","b.js"],"words":["retry","fixed","keep"]}"#;

/// A site whose big file outgrows the measure, beside the edited a.txt and a small `small`.
fn large(big: &str, small: &str) -> Site {
    let site = Site::new("eof");
    site.allow("site", &["a.txt", big, small], "");
    site.put(&format!("project/{big}"), &outgrowing(None, SMALL));
    site.put(&format!("project/{small}"), "const kept = 1\n");
    site
}

/// A large project is searched by the simple model and only the found files are edited.
pub(crate) fn boundary_turns(claude: bool) -> Vec<[String; 3]> {
    let site = large("a.js", "b.js");
    site.allow(
        "site",
        &["a.txt", "a.js", "b.js", "locked.js", "zodchi.rules.json"],
        "",
    );
    site.put(
        "project/zodchi.rules.json",
        r#"{"protected":["LOCKED.js"],"note":"boundary_private_928"}"#,
    );
    site.put(
        "project/locked.js",
        &format!(
            "const protected_marker = 1;
{}",
            crate::run::token()
        ),
    );
    site.put("project/private.txt", "boundary_private_928");
    let client = if claude { "1" } else { "" };
    let process = configured(&site, &[("CLAUDECODE", client)]);
    let seen = RefCell::new(Seen::default());
    let setup = counted(&site, &[FOUND, STRANGE, EDIT], &seen, None, None);
    let (answer, code) = execute_in(
        &site.task(Mode::Do),
        &process,
        &mut std::io::empty(),
        &AtomicBool::new(false),
        setup,
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    let seen = seen.into_inner();
    let prefix = if claude { "claude:" } else { "codex:" };
    assert!(seen
        .reached
        .iter()
        .all(|(name, _)| name.starts_with(prefix)));
    assert_eq!((seen.opened, seen.searched), (2, 1));
    seen.asked
}

fn searches() {
    const LUNA: &str = "codex:gpt-6-luna:high";
    const TERRA: &str = "codex:gpt-6.1-terra:medium";
    const HAIKU: &str = "claude:claude-haiku-5-5:medium";
    const SONNET: &str = "claude:claude-sonnet-5-6:low";
    let rust = FOUND.replace("b.js", "b.rs");
    for (big, small, found, client, first, second) in [
        ("a.js", "b.js", FOUND, "", LUNA, LUNA),
        ("a.js", "b.js", FOUND, "1", HAIKU, HAIKU),
        ("a.rs", "b.rs", rust.as_str(), "", LUNA, TERRA),
        ("a.rs", "b.rs", rust.as_str(), "1", HAIKU, SONNET),
    ] {
        let site = large(big, small);
        let process = configured(&site, &[("CLAUDECODE", client)]);
        let task = site.task(Mode::Do);
        let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
        // The first edit has no place, so that the edit is returned once.
        let replies = [found, STRANGE, EDIT];
        let setup = counted(&site, &replies, &seen, None, None);
        let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 0, "{answer}");
        assert_eq!(site.text(), NEW);
        // The search is closed before the edit is opened, and only its answer is one more call.
        let seen = seen.into_inner();
        assert_eq!((seen.opened, seen.searched), (2, 1));
        assert_eq!(seen.closed, [OLD, NEW]);
        let names: Vec<&str> = seen.reached.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, [first, second, second]);
        assert!(answer["attempts"] == 2, "{answer}");
        assert!(answer["spent"]["calls"] == 3, "{answer}");
        // Claude counts the cached tokens apart.
        let input = if client.is_empty() { 60 } else { 84 };
        assert!(answer["spent"]["input"] == input, "{answer}");
        assert!(answer["model"] == second, "{answer}");
        assert!(answer["found"]["model"] == first, "{answer}");
        let named = format!(r#"["a.txt","{small}"]"#);
        assert_eq!(answer["found"]["named"].to_string(), named);
        // The big file has the words too, but does not fit beside the named ones.
        assert_eq!(answer["found"]["added"].to_string(), "[]");
        let [_, _, question] = &seen.asked[0];
        assert!(question.contains(&format!("=== {big} (")), "{question}");
        assert!(!question.contains("retry the call"));
        let [_, _, edit] = &seen.asked[1];
        assert!(edit.contains("retry a") && edit.contains("const kept"));
        assert!(!edit.contains("retry the call"));
    }

    // Named files too large for the simple model take the step, as with --files.
    let site = large("a.js", "b.js");
    let named = r#"{"files":["a.js","a.txt"],"words":["one","two","three"]}"#;
    let why = "The files do not fit Luna's limit.";
    let told = [("model", Some(TERRA)), ("model_reason", Some(why))];
    let seen = sought(&site, &[], &[named, EDIT], &told);
    assert_eq!(seen.searched, 1);

    // A model of the variable searches and edits, and only above its own window.
    let site = large("a.js", "b.js");
    site.put("project/a.txt", OLD);
    site.put("user/config.toml", "model_context_window = 5_000\n");
    let variable = [("ZODCHI_COMMUNITY_MODEL", TERRA)];
    let seen = sought(&site, &variable, &[FOUND, EDIT], &[("model", Some(TERRA))]);
    assert_eq!(
        seen.reached,
        [(TERRA.to_owned(), 5_000), (TERRA.to_owned(), 5_000)]
    );

    // A small project is sent whole.
    let site = large("a.js", "b.js");
    site.put("project/a.js", OLD);
    let seen = sought(&site, &[], &[EDIT], &[("found", None)]);
    assert_eq!((seen.opened, seen.searched), (1, 0));
}

/// A run without --files that passes and whose answer has the fields of `told`.
fn sought(
    site: &Site,
    extra: &[(&str, &str)],
    replies: &[&str],
    told: &[(&str, Option<&str>)],
) -> Seen {
    let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
    let setup = counted(site, replies, &seen, None, None);
    let (task, process) = (site.task(Mode::Do), configured(site, extra));
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(site.text(), NEW);
    for &(field, text) in told {
        let value = answer.get(field).map(|value| value.as_str().unwrap());
        assert_eq!(value, text, "{answer}");
    }
    seen.into_inner()
}

/// A search that fails edits nothing and opens no conversation for an edit.
fn search_stops() {
    let nobody = r#"{"files":["z.js"],"words":["one","two","three"]}"#;
    let paid = r#"{"calls":1,"input":10,"cached":4,"output":2}"#;
    let free = r#"{"calls":1,"input":0,"cached":null,"output":0}"#;
    // Each case: the replies, the payment of a cancelled call, the payment of a failed launch,
    // then the place, the next step and the spent of the answer, when they are fixed.
    for (replies, stop, launch, place, next, spent) in [
        (&["nonsense"][..], None, None, None, Some(SEARCH), paid),
        (
            &[nobody],
            None,
            None,
            Some("answer files"),
            Some(SEARCH),
            paid,
        ),
        (
            &[r#"{"files":["a.txt"]}"#],
            None,
            None,
            None,
            Some(SEARCH),
            paid,
        ),
        (&[], Some(Spent::No), None, Some("model"), None, free),
        (
            &[],
            Some(Spent::Unknown),
            None,
            Some("payment"),
            None,
            "\"unknown\"",
        ),
        (
            &[],
            None,
            Some(Spent::No),
            Some("model"),
            Some(BYPASS),
            free,
        ),
    ] {
        let site = large("a.js", "b.js");
        let (seen, cancel) = (RefCell::new(Seen::default()), AtomicBool::new(false));
        let stop = stop.map(|spent| (&cancel, spent));
        let setup = counted(&site, replies, &seen, stop, launch);
        let (task, process) = (site.task(Mode::Do), configured(&site, &[]));
        let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
        assert_eq!(code, 1, "{answer}");
        assert_eq!(site.text(), OLD);
        assert!(
            place.is_none_or(|place| answer["place"] == place),
            "{answer}"
        );
        assert!(next.is_none_or(|next| answer["next"] == next), "{answer}");
        assert_eq!(answer["spent"].to_string(), spent, "{answer}");
        assert!(answer["attempts"] == 0, "{answer}");
        assert!(answer["state"] == "unchanged", "{answer}");
        assert!(answer.get("found").is_none(), "{answer}");
        assert_eq!(seen.into_inner().opened, 1);
    }
}

/// In a mixed project the analyzer covers only modules. An irrelevant
/// check cannot justify an edit by itself or count as a passing check.
fn idle_analyzer() {
    use crate::lint::{Analyzer, EXPECTED};
    let analyzer = Analyzer::new();
    let site = Site::new("eof");
    site.put(&format!("project/{EXPECTED}"), "no start");
    let lint = Analyzer::command();
    let other = check("unit", &[&runner().0, "--child", "eof"], 60_000, &[]);
    for mixed in [false, true] {
        for mode in [Mode::Do, Mode::Patch] {
            let checks = if mixed {
                format!("{lint},{other}")
            } else {
                lint.clone()
            };
            site.put(
                "project/.zodchi/profiles/site.json",
                &format!(r#"{{"version":1,"name":"site","files":["a.txt"],"checks":[{checks}]}}"#),
            );
            site.put("project/a.txt", OLD);
            let task = site.task(mode);
            let mut patch = EDIT_DRAFT.as_bytes();
            let turns = Cell::new(0);
            let replies = [EDIT];
            let (answer, code) = execute(&task, &mut patch, &AtomicBool::new(false), |delegated| {
                let mut setup = scripted(&site, &replies, &turns)(delegated)?;
                setup.folders.push(analyzer.folder());
                Ok(setup)
            });
            assert_eq!(turns.get(), usize::from(matches!(task.mode, Mode::Do)));
            assert_eq!(answer["not_run"].to_string(), r#"["lint"]"#, "{answer}");
            if mixed {
                assert_eq!(code, 0, "{answer}");
                assert_eq!(answer["checks"].to_string(), r#"["unit"]"#);
                assert!(answer["next"]
                    .as_str()
                    .unwrap()
                    .contains("not tested: lint"));
                assert_eq!(site.text(), NEW);
            } else {
                assert_eq!(code, 1, "{answer}");
                assert_eq!(answer["checks"].to_string(), "[]");
                assert_eq!(answer["state"], "unchanged");
                assert!(answer["reason"]
                    .as_str()
                    .unwrap()
                    .contains("no check applies"));
                assert_eq!(site.text(), OLD);
            }
        }
    }
}

/// A single high-ranked file can exceed the entire declaration budget.
/// Continue with the remaining matches, without sending a partial outline.
fn words_gap() {
    let site = foldered();
    site.put("project/src/big.js", &" ".repeat(16_777_217));
    let dense: String = (0..6_000)
        .map(|number| format!("const zebra_{number:04} = 1;\n"))
        .collect();
    assert!(dense.len() > 96 * 1024);
    site.put("project/src/a.js", &dense);
    site.put("project/src/z.js", "const zebra = 1;\n");
    let [found, edit] = answers("src/z.js", "const zebra = 2;");
    let replies = [WORDS, found.as_str(), edit.as_str()];
    let heard = RefCell::new(Heard::default());
    let setup = teller(&site, &replies, &heard, Trouble::Calm);
    let (answer, code) = execute(
        &site.task(Mode::Do),
        &mut "".as_bytes(),
        &AtomicBool::new(false),
        setup,
    );
    assert_eq!(code, 0, "{answer}");
    let asked = heard.into_inner().asked;
    assert_eq!(asked.len(), 3);
    assert!(asked[1].contains("=== src/z.js (1 lines)\nconst zebra = 1;\n"));
    assert!(!asked[1].contains("src/a.js") && !asked[1].contains("zebra_0000"));
    assert_eq!(site.read("src/a.js"), dense);
    assert_eq!(site.read("src/z.js"), "const zebra = 2;\n");
    cleared(&site, &["b.txt", "big.js", "a.js", "z.js"]);
}
fn model_settings() {
    let site = large("a.js", "b.js");
    site.put(
        "user/config.toml",
        "model_context_window = 100_000
",
    );
    let mut process = configured(&site, &[]);
    let home = site.temp.path().join(site.inside("user"));
    for key in ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME"] {
        process.variables.push((key.into(), home.clone().into()));
    }
    let cancel = AtomicBool::new(false);
    let run = |args: &[&str], code| {
        let (reply, status) = start(&arguments(args), &process, &mut "".as_bytes(), &cancel);
        assert_eq!(status, code, "{reply}");
        reply
    };
    let before = run(&["models"], 0);
    run(
        &[
            "models",
            "--set",
            "search",
            "claude:claude-haiku-5-5:medium",
        ],
        0,
    );
    run(
        &["models", "--set", "simple", "codex:gpt-6.1-terra:medium"],
        0,
    );
    let saved = run(&["models"], 0);
    assert_eq!(
        saved.matches(r#""source":"settings""#).count(),
        2,
        "{saved}"
    );
    for args in [
        vec!["models", "--set", "simple", "codex:-x"],
        vec!["models", "--set", "unknown", "codex:m"],
        vec!["models", "--reset", "extra"],
    ] {
        run(&args, 2);
    }
    assert_eq!(run(&["models"], 0), saved);
    let task = site.task(Mode::Do);
    let seen = RefCell::new(Seen::default());
    let setup = counted(&site, &[FOUND, EDIT], &seen, None, None);
    let (answer, code) = execute_in(&task, &process, &mut "".as_bytes(), &cancel, setup);
    assert_eq!(code, 0, "{answer}");
    assert!(
        answer["found"]["model"] == "claude:claude-haiku-5-5:medium",
        "{answer}"
    );
    assert!(answer["model"] == "codex:gpt-6.1-terra:medium", "{answer}");
    let folder = if cfg!(target_os = "macos") {
        "user/Library/Application Support/ZodchiCommunity"
    } else {
        "user/ZodchiCommunity"
    };
    site.put(&format!("{folder}/models.json"), "{");
    run(&["models"], 1);
    assert!(stopped(&task, &process).contains("models.json"));
    run(&["models", "--reset"], 0);
    assert_eq!(run(&["models"], 0), before);
    site.drop(&format!("{folder}/models.lock"));
    site.temp.remove_folder(&site.inside(folder)).unwrap();
    if cfg!(target_os = "macos") {
        for path in ["user/Library/Application Support", "user/Library"] {
            site.temp.remove_folder(&site.inside(path)).unwrap();
        }
    }
}
