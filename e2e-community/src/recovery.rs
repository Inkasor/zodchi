//! The real command entry point with private user folders and only Rust checks.

use crate::host::{check, Folder};
use crate::Case;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use zodchi_community::command::{start, Process};

pub const CASES: &[Case] = &[
    ("community-recovery-timeout", timeout),
    ("community-recovery-init", init),
    ("community-edt-unicode", edt_unicode),
    ("community-recovery-nested-init", nested_init),
    ("community-recovery-overlapping", overlapping),
    ("community-recovery-expired", expired),
    ("community-consent-preview", preview),
    ("community-consent-foreign", foreign),
    ("community-consent-package-checks", package_checks),
    ("community-consent-build-output", build_output),
    ("community-consent-instruction", instruction),
    ("community-consent-profile", untrusted),
    ("community-consent-defaults", defaults),
    ("community-consent-data", approval_store),
    ("community-consent-input", changed_while_reading),
    ("community-consent-sandbox", sandbox),
    ("community-recovery-between-writes", between_writes),
    ("community-recovery-conflict", conflict),
    ("community-recovery-subfolder", subfolder),
    ("community-recovery-stores", stores),
    ("community-recovery-unavailable", unavailable),
];

const A: &str = "// before a\r\n";
const B: &str = "// before b\n";
const NEW_A: &str = "// after a\r\n";
const NEW_B: &str = "// after b\n";
const PATCH: &str = "*** Begin Patch
*** Update File: a.rs
@@
-// before a
+// after a
*** Update File: b.rs
@@
-// before b
+// after b
*** End Patch
";
const BACK: &str = r#""recovered":["a.rs","b.rs"]"#;
const PROFILE: &str = "project/.zodchi/profiles/site.json";
const STORE: &str = "ZodchiCommunity";

/// Only the patch is allowed to run through checks. A do reaches the normal
/// cancellation point without opening a session, even if a client is installed.
fn process(base: &Path) -> Process {
    let home = base.join("home");
    let mut variables = ["HOME", "USERPROFILE", "LOCALAPPDATA", "XDG_DATA_HOME"]
        .map(|key| (key.into(), home.clone().into_os_string()))
        .to_vec();
    variables.push(("PATH".into(), base.join("bin").into_os_string()));
    Process {
        variables,
        program: std::env::current_exe().unwrap(),
        temporary: base.join("temp"),
    }
}

fn invoke(base: &Path, words: &[&str], project: &str) -> (String, u8, u64) {
    invoke_with(&process(base), words, &base.join(project))
}

fn invoke_with(process: &Process, words: &[&str], project: &Path) -> (String, u8, u64) {
    let mut args = crate::command::arguments(words);
    args.extend(["--project".into(), project.as_os_str().to_owned()]);
    let mut input = io::Cursor::new(PATCH.as_bytes());
    let cancel = AtomicBool::new(words[0] == "do");
    let (answer, code) = start(&args, process, &mut input, &cancel);
    (answer, code, input.position())
}

pub(crate) fn patch(base: &str) -> io::Result<ExitCode> {
    let (answer, _, _) = invoke(Path::new(base), &["patch"], "project");
    Err(io::Error::other(format!("expected to be killed: {answer}")))
}

/// Signal only after the check has actually read both replacements. A timeout
/// also releases this check if the parent test itself is interrupted.
pub(crate) fn checking() -> io::Result<ExitCode> {
    assert_eq!(fs::read("a.rs")?, NEW_A.as_bytes());
    assert_eq!(fs::read("b.rs")?, NEW_B.as_bytes());
    if Path::new(".manual").exists() {
        fs::write(
            "b.rs",
            b"// concurrent edit
",
        )?;
    }
    fs::write(".checking", b"ready")?;
    let since = Instant::now();
    while Path::new(".checking").exists() && since.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(ExitCode::FAILURE)
}

pub(crate) fn tool(name: &str) -> bool {
    std::env::current_exe().unwrap().file_stem() == Some(name.as_ref())
}

/// The Rust runner stands in for the tools in trial commands.
pub(crate) fn trial() -> io::Result<ExitCode> {
    fs::write(".tried", b"started")?;
    assert_eq!(fs::read("a.rs")?, A.as_bytes());
    assert_eq!(fs::read("b.rs")?, B.as_bytes());
    Ok(ExitCode::SUCCESS)
}

struct Site(Folder);

impl Site {
    fn new() -> Self {
        let site = Self(Folder::new());
        for path in [
            "home",
            "temp",
            "bin",
            "project/sub",
            "project/.zodchi/profiles",
        ] {
            fs::create_dir_all(site.path(path)).unwrap();
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--child", "stage-cargo"])
            .current_dir(site.path("bin"))
            .status()
            .unwrap();
        assert!(status.success());
        site.profile("checking");
        fs::write(site.path("project/a.rs"), A).unwrap();
        fs::write(site.path("project/b.rs"), B).unwrap();
        site
    }

    fn profile(&self, mode: &str) {
        let item = check("test", &["cargo", "--child", mode], 60_000, &[]);
        let text =
            format!(r#"{{"version":1,"name":"site","files":["a.rs","b.rs"],"checks":[{item}]}}"#);
        fs::write(self.path(PROFILE), text).unwrap();
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.0.path.join(relative)
    }

    fn store(&self) -> PathBuf {
        let parent = if cfg!(target_os = "macos") {
            "home/Library/Application Support"
        } else {
            "home"
        };
        self.path(parent).join(STORE)
    }

    fn texts(&self, a: &str, b: &str) {
        assert_eq!(fs::read(self.path("project/a.rs")).unwrap(), a.as_bytes());
        assert_eq!(fs::read(self.path("project/b.rs")).unwrap(), b.as_bytes());
    }

    fn run(&self, words: &[&str], expected: u8) -> String {
        let (answer, code, read) = invoke(&self.0.path, words, "project");
        assert_eq!(code, expected, "{answer}");
        if words[0] != "patch" || expected != 0 {
            assert_eq!(read, 0, "{answer}");
        }
        answer
    }

    fn authorize(&self) {
        let answer = self.run(&["patch"], 1);
        let approval = field(&answer, "approval");
        let approved = self.run(&["init", "--trust", approval], 0);
        assert!(approved.contains(r#""state":"approved""#), "{approved}");
    }

    fn manifest(&self) {
        fs::write(
            self.path("project/Cargo.toml"),
            "[package]\nname = 'site'\n",
        )
        .unwrap();
    }

    fn kill(&self) -> PathBuf {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--child", "patch"])
            .arg(&self.0.path)
            .spawn()
            .unwrap();
        let ready = self.path("project/.checking");
        let since = Instant::now();
        while !fs::read(&ready).is_ok_and(|bytes| bytes == b"ready") {
            assert_eq!(
                child.try_wait().unwrap(),
                None,
                "patch ended before its check"
            );
            if since.elapsed() >= Duration::from_secs(10) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("the check never started");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        fs::remove_file(ready).unwrap();
        self.texts(NEW_A, NEW_B);
        let mut records = records(&self.store());
        assert_eq!(records.len(), 1);
        records.pop().unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        // Only this fresh, test-owned tree. No real user folder is passed in.
        // The killed patch can leave its check exiting with the fixture still open.
        let since = Instant::now();
        loop {
            match fs::remove_dir_all(&self.0.path) {
                Ok(()) => break,
                Err(error)
                    if cfg!(windows)
                        && error.kind() == io::ErrorKind::PermissionDenied
                        && since.elapsed() < Duration::from_secs(10) =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("cannot remove recovery fixture: {error}"),
            }
        }
    }
}

fn records(store: &Path) -> Vec<PathBuf> {
    fs::read_dir(store)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some("undo".as_ref()))
        .collect()
}

/// Only read the hex/dot identifiers in these controlled command fixtures.
fn field<'a>(answer: &'a str, name: &str) -> &'a str {
    let key = format!(r#""{name}":""#);
    let (_, value) = answer
        .split_once(&key)
        .unwrap_or_else(|| panic!("no {name}: {answer}"));
    let (id, _) = value.split_once('"').unwrap();
    assert!(!id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '.'));
    id
}

fn init() {
    let site = Site::new();
    site.manifest();
    site.authorize();
    let interrupted = site.kill();
    let before = site.run(&["init"], 0);
    assert!(before.contains(BACK));
    assert!(!site.path("project/.tried").exists());
    assert!(!interrupted.exists());
    site.texts(A, B);
    let plan = field(&before, "plan");
    let record = site.kill();
    let profile = fs::read(site.path(PROFILE)).unwrap();
    let answer = site.run(&["init", "--try", plan], 0);
    assert!(answer.contains(BACK), "{answer}");
    assert_eq!(answer.matches(r#""trial":"passed""#).count(), 4, "{answer}");
    assert!(site.path("project/.tried").exists());
    assert_eq!(fs::read(site.path(PROFILE)).unwrap(), profile);
    assert!(!record.exists());
    site.texts(A, B);
    assert!(!site.run(&["init"], 0).contains(r#""recovered":"#));
    // An interrupted edit still needs recovery if the old profile is gone.
    let record = site.kill();
    fs::rename(site.path(PROFILE), site.path("old-profile")).unwrap();
    fs::remove_file(site.path("project/.tried")).unwrap();
    let answer = site.run(&["init", "--write", field(&answer, "receipt")], 0);
    assert!(!site.path("project/.tried").exists());
    assert!(answer.contains(BACK), "{answer}");
    assert!(answer.contains(r#""state":"written""#), "{answer}");
    assert!(site.path("project/.zodchi/profiles/project.json").is_file());
    assert!(!record.exists());
    site.texts(A, B);
}

fn timeout() {
    use crate::command::{scripted, Site as Project};
    use zodchi_community::command::{execute, Mode};
    let edit = r#"{"edits":[{"file":"a.rs","start":1,"end":1,"lines":["// after a"]},{"file":"b.rs","start":1,"end":1,"lines":["// after b"]}]}"#;
    for concurrent in [false, true] {
        let site = Project::new("checking");
        let item = check(
            "test",
            &[&crate::host::runner().0, "--child", "checking"],
            2000,
            &[],
        );
        let profile =
            format!(r#"{{"version":1,"name":"site","files":["a.rs","b.rs"],"checks":[{item}]}}"#);
        site.put("project/.zodchi/profiles/site.json", &profile);
        site.put("project/a.rs", A);
        site.put("project/b.rs", B);
        if concurrent {
            site.put("project/.manual", "yes");
        }
        let calls = std::cell::Cell::new(0);
        let replies = [edit, edit];
        let (answer, code) = execute(
            &site.task(Mode::Do),
            &mut io::empty(),
            &AtomicBool::new(false),
            scripted(&site, &replies, &calls),
        );
        assert_eq!(code, 1, "{answer}");
        assert!(site.has(".checking"), "{answer}");
        assert_eq!(calls.get(), 1, "{answer}");
        assert_eq!(answer["spent"]["calls"], 1, "{answer}");
        assert_eq!(site.read("a.rs").as_bytes(), A.as_bytes());
        if concurrent {
            assert_eq!(answer["state"], "partly restored", "{answer}");
            assert_eq!(
                site.read("b.rs"),
                "// concurrent edit
"
            );
        } else {
            assert_eq!(answer["state"], "unchanged", "{answer}");
            assert_eq!(answer["place"], "test", "{answer}");
            assert!(answer["reason"].as_str().unwrap().contains("exceeded"));
            assert_eq!(site.read("b.rs").as_bytes(), B.as_bytes());
        }
    }
}

fn between_writes() {
    let site = Site::new();
    site.authorize();
    let before = site.run(&["do", "edit"], 1);
    assert!(before.contains(r#""place":"cancelled""#), "{before}");
    assert!(before.contains(r#""calls":0"#), "{before}");

    let record = site.kill();
    // The kill follows both swaps. Simulate only b.rs swapped on disk rather
    // than timing a kill between swaps, leaving the two-file record intact.
    fs::write(site.path("project/a.rs"), A).unwrap();
    site.texts(A, NEW_B);

    let after = site.run(&["do", "edit"], 1);
    assert!(after.contains(r#""recovered":["b.rs"]"#), "{after}");
    assert!(after.contains(r#""place":"cancelled""#), "{after}");
    assert!(after.contains(r#""calls":0"#), "{after}");
    site.texts(A, B);
    assert!(!record.exists());
}

fn conflict() {
    let site = Site::new();
    site.manifest();
    site.authorize();
    let record = site.kill();
    let saved = fs::read(&record).unwrap();
    let manual = "// manual\n";
    fs::write(site.path("project/b.rs"), manual).unwrap();
    let first = site.run(&["init"], 1);
    assert!(first.contains(r#""state":"partly restored""#), "{first}");
    assert!(first.contains(r#""recovered":["a.rs"]"#), "{first}");
    for command in [
        &["init", "--write", "stale"][..],
        &["init", "--try", "stale"],
        &["init", "--trust", "stale"],
        &["do", "edit"],
        &["patch"],
    ] {
        let answer = site.run(command, 1);
        assert!(answer.contains(r#""place":"recovery""#), "{answer}");
        assert!(answer.contains("b.rs"), "{answer}");
        assert!(answer.contains(r#""attempts":0"#), "{answer}");
        assert!(!answer.contains(r#""recovered":"#), "{answer}");
        assert!(!site.path("project/.tried").exists());
        assert_eq!(fs::read(&record).unwrap(), saved);
        site.texts(A, manual);
    }
    fs::write(site.path("project/b.rs"), NEW_B).unwrap();
    let answer = site.run(&["do", "edit"], 1);
    assert!(answer.contains(r#""recovered":["b.rs"]"#), "{answer}");
    assert!(answer.contains(r#""place":"cancelled""#), "{answer}");
    assert!(answer.contains(r#""calls":0"#), "{answer}");
    assert!(!record.exists());
    site.texts(A, B);
}

fn subfolder() {
    let site = Site::new();
    site.profile("eof");
    site.authorize();
    site.profile("checking");
    site.authorize();
    site.kill();
    site.profile("eof");
    let (answer, code, read) = invoke(&site.0.path, &["patch"], "project/sub");
    assert_eq!(code, 0, "{answer}");
    assert_eq!(read, PATCH.len() as u64);
    assert!(answer.contains(BACK), "{answer}");
    assert!(answer.contains(r#""checks":["test"]"#), "{answer}");
    site.texts(NEW_A, NEW_B);
    assert!(records(&site.store()).is_empty());
    assert!(!site.run(&["init"], 0).contains(BACK));
    site.texts(NEW_A, NEW_B);
}

fn stores() {
    let site = Site::new();
    site.authorize();
    let first = site.kill();
    let saved = fs::read(&first).unwrap();
    let temp = site.path("temp").join(STORE);
    assert!(!temp.exists());
    fs::create_dir(&temp).unwrap();
    let name = first.file_name().unwrap();
    let second = temp.join(name);
    let forged = std::str::from_utf8(&saved)
        .unwrap()
        .replace("before", "forged");
    assert_ne!(forged.as_bytes(), saved);
    fs::write(&second, &forged).unwrap();
    let aside = site.path("aside");
    for dual in [true, false] {
        if !dual {
            fs::rename(site.store(), &aside).unwrap();
        }
        for words in [&["init"][..], &["patch"], &["do", "edit"], &["do", "edit"]] {
            let answer = site.run(words, 1);
            assert_eq!(answer.contains("two undo records"), dual, "{answer}");
            for part in [
                r#""place":"recovery""#,
                r#""attempts":0"#,
                r#""calls":0"#,
                "temporary",
                name.to_str().unwrap(),
                "Back up",
                "compare",
                "privately",
                "decide what to keep",
                "aside",
            ] {
                assert!(answer.contains(part), "{answer}");
            }
            assert!(!answer.contains(r#""recovered":"#));
            assert!(!site.path("project/.tried").exists());
            assert_eq!(first.exists(), dual);
            let original = if dual {
                first.clone()
            } else {
                aside.join(name)
            };
            assert_eq!(fs::read(original).unwrap(), saved);
            assert_eq!(fs::read(&second).unwrap(), forged.as_bytes());
            site.texts(NEW_A, NEW_B);
        }
    }
    fs::rename(&second, site.path("legacy")).unwrap();
    fs::rename(aside, site.store()).unwrap();
    let answer = site.run(&["init", "--write", "stale"], 1);
    assert!(answer.contains(BACK), "{answer}");
    assert!(answer.contains("profile already"), "{answer}");
    assert!(!first.exists());
    assert!(!second.exists());
    assert_eq!(fs::read(site.path("legacy")).unwrap(), forged.as_bytes());
    site.texts(A, B);
}

fn unavailable() {
    let site = Site::new();
    site.profile("eof");
    let store = site.store();
    fs::create_dir_all(store.parent().unwrap()).unwrap();
    fs::write(&store, "not a folder").unwrap();
    for command in [&["patch"][..], &["do", "edit"], &["init"]] {
        let answer = site.run(command, 1);
        assert!(answer.contains(r#""place":"recovery""#), "{answer}");
        assert!(answer.contains("undo"), "{answer}");
        assert_eq!(fs::read(&store).unwrap(), b"not a folder");
        assert!(!site.path("temp").join(STORE).exists());
        site.texts(A, B);
    }
    fs::rename(&store, site.path("aside")).unwrap();
    site.authorize();
    let answer = site.run(&["patch"], 0);
    assert!(answer.contains(r#""checks":["test"]"#), "{answer}");
    assert!(records(&store).is_empty());
    site.texts(NEW_A, NEW_B);

    let site = Site::new();
    site.authorize();
    let record = site.kill();
    let saved = fs::read(&record).unwrap();
    let project = site.path("project");
    let mut local = process(&project);
    local.temporary = site.path("temp");
    let folder = project.join(site.store().strip_prefix(&site.0.path).unwrap());
    let planted = folder.join(record.file_name().unwrap());
    fs::remove_file(record).unwrap();
    for exists in [false, true] {
        if exists {
            fs::create_dir_all(&folder).unwrap();
            fs::write(&planted, &saved).unwrap();
        }
        for words in [&["init"][..], &["patch"], &["do", "edit"]] {
            let mut args = crate::command::arguments(words);
            args.extend(["--project".into(), project.clone().into_os_string()]);
            let mut input = io::Cursor::new(PATCH.as_bytes());
            let (answer, code) = start(&args, &local, &mut input, &AtomicBool::new(true));
            assert_eq!(code, 1, "{answer}");
            assert!(answer.contains(r#""place":"recovery""#), "{answer}");
            assert_eq!(input.position(), 0);
            assert!(!local.temporary.join(STORE).exists());
            assert_eq!(project.join("home").exists(), exists);
            if exists {
                assert_eq!(fs::read(&planted).unwrap(), saved);
                assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
            }
            site.texts(NEW_A, NEW_B);
        }
    }
}

fn preview() {
    let site = Site::new();
    site.manifest();
    fs::remove_file(site.path(PROFILE)).unwrap();
    for words in [
        &["init"][..],
        &["init", "--browser"],
        &["init", "--no-browser"],
    ] {
        let answer = site.run(words, 0);
        assert!(!site.path("project/.tried").exists(), "{answer}");
        assert_eq!(
            answer.matches(r#""trial":"not tried""#).count(),
            4,
            "{answer}"
        );
    }
    site.run(&["init", "--write"], 2);
    assert!(!site.path("project/.tried").exists());
    assert!(!site.path("project/.zodchi/profiles/project.json").exists());
}

fn foreign() {
    let site = Site::new();
    fs::remove_file(site.path(PROFILE)).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--child", "stage-foreign"])
        .current_dir(site.path("bin"))
        .status()
        .unwrap();
    assert!(status.success());
    let inputs = [
        (
            "project/package.json",
            r#"{"scripts":{"test":"node check.js"}}"#,
        ),
        ("project/check.js", "// JS fixture\r\n"),
        ("project/pyproject.toml", "[tool.pytest.ini_options]\n"),
        ("project/test_main.py", "# Python fixture\n"),
    ];
    for (name, text) in inputs {
        fs::write(site.path(name), text).unwrap();
    }
    let answer = site.run(&["init"], 0);
    assert!(!site.path("project/.tried").exists(), "{answer}");
    assert!(answer.contains("npm run test") && answer.contains("pytest"));
    assert!(answer.contains("without a sandbox"), "{answer}");
    let plan = field(&answer, "plan");
    let marker = site.path("project/.tried");
    let profile = site.path("project/.zodchi/profiles/project.json");
    let stale = |words: &[&str]| {
        let denied = site.run(words, 1);
        assert!(denied.contains("consent"), "{denied}");
        assert!(!marker.exists() && !profile.exists());
    };
    stale(&["init", "--browser", "--try", plan]);
    stale(&["init", "--write", plan]);
    let another = Site::new();
    another.manifest();
    another.run(&["init", "--try", plan], 1);
    assert!(!another.path("project/.tried").exists());
    let run = site.run(&["init", "--try", plan], 0);
    assert_eq!(run.matches(r#""trial":"passed""#).count(), 2, "{run}");
    assert!(marker.exists() && !profile.exists());
    let receipt = field(&run, "receipt");
    fs::remove_file(&marker).unwrap();
    stale(&["init", "--write", &receipt.replace(".11", ".01")]);
    for (index, other) in [
        (0, r#"{"scripts":{"test":"node other.js"}}"#),
        (
            0,
            r#"{"scripts":{"test":"node check.js","pretest":"node other.js"}}"#,
        ),
        (
            0,
            r#"{"scripts":{"build":"node build.js","test":"node check.js"}}"#,
        ),
        (1, "// changed script\n"),
        (2, "[tool.pytest.ini_options]\naddopts='-q'\n"),
        (2, "[tool.ruff]\n"),
        (3, "# changed Python test\n"),
    ] {
        let (name, text) = inputs[index];
        fs::write(site.path(name), other).unwrap();
        stale(&["init", "--try", plan]);
        stale(&["init", "--write", receipt]);
        fs::write(site.path(name), text).unwrap();
    }
    let written = site.run(&["init", "--write", receipt], 0);
    assert_eq!(written.matches(r#""trial":"saved""#).count(), 2);
    assert!(!marker.exists());
    let saved = fs::read(&profile).unwrap();
    site.run(&["init", "--write", receipt], 1);
    assert_eq!(fs::read(&profile).unwrap(), saved);
    // The automatic local approval is scoped to this exact project and its checks.
    let cancelled = site.run(&["do", "edit"], 1);
    assert!(cancelled.contains("cancelled"), "{cancelled}");
    fs::write(site.path(inputs[1].0), "// changed after approval\n").unwrap();
    assert!(site.run(&["patch"], 1).contains("consent"));
    assert!(!marker.exists());
    fs::write(site.path(inputs[1].0), inputs[1].1).unwrap();
    fs::write(
        site.path(inputs[0].0),
        r#"{"scripts":{"test":"node other.js"}}"#,
    )
    .unwrap();
    let refused = site.run(&["patch"], 1);
    assert!(refused.contains("consent"), "{refused}");
    assert!(!marker.exists());
    fs::write(site.path(inputs[0].0), inputs[0].1).unwrap();
    for (name, text) in inputs {
        assert_eq!(fs::read(site.path(name)).unwrap(), text.as_bytes());
    }
}

/// A project supplied with checks needs the same opt-in reminder as a new one.
/// Look in its root even when the edit started in a subfolder. Do not add it.
fn instruction() {
    let site = Site::new();
    site.profile("eof");
    let profile = fs::read(site.path(PROFILE)).unwrap();
    let agents = site.path("project/AGENTS.md");
    let claude = site.path("project/CLAUDE.md");
    let reference = b"Read @AGENTS.md first.\n";
    fs::write(&claude, reference).unwrap();
    let review = site.run(&["do", "edit"], 1);
    let id = field(&review, "approval");
    let refused = site.run(&["init", "--trust", "stale"], 1);
    for answer in [review.as_str(), &refused] {
        assert!(!answer.contains(r#""instruction":"#), "{answer}");
    }
    let approve = || {
        let (answer, code, read) = invoke(&site.0.path, &["init", "--trust", id], "project/sub");
        assert_eq!((code, read), (0, 0), "{answer}");
        assert!(answer.contains("No checks ran."), "{answer}");
        let path = review.split_once(r#""project":""#).unwrap().1;
        let (project, _) = path.split_once('"').unwrap();
        assert!(
            answer.contains(&format!(r#""project":"{project}""#)),
            "{answer}"
        );
        answer
    };
    let answer = approve();
    let line = "For every change of code use the skill `zodchi-community` before you search or read files of the project.";
    let expected = format!(r#""instruction":{{"files":["AGENTS.md"],"text":"{line}"}}"#);
    assert!(answer.contains(&expected), "{answer}");
    assert!(answer.contains("Add it only on a yes."), "{answer}");
    assert!(!agents.exists());
    assert!(!site.path("project/sub/AGENTS.md").exists());
    fs::write(&agents, line).unwrap();
    let again = approve();
    assert!(!again.contains(r#""instruction":"#), "{again}");
    assert!(!again.contains("Add it only on a yes."), "{again}");
    assert_eq!(fs::read(&agents).unwrap(), line.as_bytes());
    assert_eq!(fs::read(&claude).unwrap(), reference);
    assert_eq!(fs::read(site.path(PROFILE)).unwrap(), profile);
    site.texts(A, B);
    let result = site.run(&["patch"], 0);
    assert!(result.contains(r#""checks":["test"]"#), "{result}");
    site.texts(NEW_A, NEW_B);
}

fn untrusted() {
    let site = Site::new();
    site.profile("eof");
    let (answer, code, _) = invoke(&site.0.path, &["patch"], "project");
    assert_eq!(code, 1, "{answer}");
    site.texts(A, B);
    assert!(answer.contains("consent"), "{answer}");
    assert!(answer.contains(r#""argv":["cargo","--child","eof"]"#));
    let id = field(&answer, "approval");
    let refused = site.run(&["do", "edit"], 1);
    assert_eq!(field(&refused, "approval"), id);
    site.profile("checking");
    site.run(&["init", "--trust", id], 1);
    assert_ne!(field(&site.run(&["patch"], 1), "approval"), id);
    site.profile("eof");
    site.authorize();
    let other = Site::new();
    other.profile("eof");
    other.run(&["init", "--trust", id], 1);
    site.profile("checking");
    assert!(site.run(&["patch"], 1).contains("consent"));
    assert!(!site.path("project/.checking").exists());
    site.profile("eof");
    assert!(site.run(&["patch"], 0).contains(r#""checks":["test"]"#));
    site.texts(NEW_A, NEW_B);

    let site = Site::new();
    let original = grant_original(&site);
    let sibling = site.path("sibling");
    fs::create_dir_all(sibling.join(".zodchi/profiles")).unwrap();
    for file in ["a.rs", "b.rs", "index.html", ".zodchi/profiles/site.json"] {
        fs::copy(site.path("project").join(file), sibling.join(file)).unwrap();
    }
    changed_context(&site, &process(&site.0.path), &sibling, &original, "none");
    accepted_original(&site);
}

fn grant_original(site: &Site) -> String {
    site.profile("observe");
    let page = include_str!("../fixtures/controls.html")
        .replace("0.05", "0.01")
        .replace("type=button", "type=reset");
    fs::write(site.path("project/index.html"), page).unwrap();
    let answer = site.run(&["patch"], 1);
    assert!(answer.contains(r#""isolation":"none""#), "{answer}");
    let id = field(&answer, "approval");
    let approved = site.run(&["init", "--trust", id], 0);
    assert!(approved.contains(r#""state":"approved""#), "{approved}");
    assert!(!site.path("project/trace").exists());
    id.to_owned()
}

fn accepted_original(site: &Site) {
    let answer = site.run(&["patch"], 0);
    assert!(answer.contains(r#""checks":["test"]"#), "{answer}");
    site.texts(NEW_A, NEW_B);
    assert!(site.path("project/trace").exists());
}

fn changed_context(
    site: &Site,
    process: &Process,
    project: &Path,
    original: &str,
    isolation: &str,
) {
    let refused = |words: &[&str]| {
        let (answer, code, read) = invoke_with(process, words, project);
        assert_eq!(code, 1, "{answer}");
        assert_eq!(read, 0, "{answer}");
        assert!(answer.contains(r#""place":"consent""#), "{answer}");
        let (_, next) = answer.split_once(r#""next":""#).unwrap();
        let (next, _) = next.split_once('"').unwrap();
        assert!(
            next.contains("same client, project and isolation context"),
            "{answer}"
        );
        assert!(next.contains("fresh consent only if you agree"), "{answer}");
        assert!(!answer.contains("private-client-bin"), "{answer}");
        assert_eq!(fs::read(project.join("a.rs")).unwrap(), A.as_bytes());
        assert_eq!(fs::read(project.join("b.rs")).unwrap(), B.as_bytes());
        assert!(!project.join("trace").exists());
        site.texts(A, B);
        assert!(!site.path("project/trace").exists());
        if words[0] != "init" {
            assert!(answer.contains(r#""state":"unchanged""#), "{answer}");
            assert!(
                answer.contains(&format!(r#""isolation":"{isolation}""#)),
                "{answer}"
            );
            assert!(answer.contains(r#""ok":false"#), "{answer}");
            assert!(answer.contains(r#""attempts":0"#), "{answer}");
            assert!(answer.contains(r#""calls":0"#), "{answer}");
            assert!(answer.contains(r#""argv":["cargo","--child","observe"]"#));
            assert!(next.contains("init --trust"), "{answer}");
        }
        answer
    };
    let review = refused(&["patch"]);
    let id = field(&review, "approval");
    assert_ne!(id, original);
    let rejected = refused(&["init", "--trust", original]);
    assert!(rejected.contains("the reviewed project, isolation or profiles changed"));
    assert_eq!(field(&refused(&["patch"]), "approval"), id);
    assert_eq!(field(&refused(&["do", "edit"]), "approval"), id);
}

/// Identical argv does not authorize an additional launch before the edit.
fn defaults() {
    let site = Site::new();
    site.profile("observe");
    let path = site.path(PROFILE);
    let ordinary = fs::read_to_string(&path).unwrap();
    let page = include_str!("../fixtures/controls.html")
        .replace("0.05", "0.01")
        .replace("type=button", "type=reset");
    fs::write(site.path("project/index.html"), page).unwrap();
    let trace = site.path("project/trace");
    let review = site.run(&["patch"], 1);
    let old = field(&review, "approval");
    site.run(&["init", "--trust", old], 0);
    let opted = ordinary.replace("60000", r#"60000,"compare":"defaults""#);
    fs::write(&path, opted).unwrap();
    let next = site.run(&["patch"], 1);
    assert!(next.contains(r#""compare":"defaults""#), "{next}");
    assert!(next.contains("before the edit and after each applied attempt"));
    site.run(&["init", "--trust", old], 1);
    site.run(&["init", "--trust", field(&next, "approval")], 0);
    assert!(!trace.exists());
    site.run(&["patch"], 0);
    site.texts(NEW_A, NEW_B);
    assert_eq!(fs::read_to_string(trace).unwrap().lines().count(), 2);
}

/// Neither a project nor the temporary fallback store grants authority.
fn approval_store() {
    let site = Site::new();
    site.profile("eof");
    let denied = site.run(&["patch"], 1);
    let id = field(&denied, "approval");
    site.run(&["init", "--trust", id], 0);
    let file = format!("{id}.approved");
    let stored = site.store().join(&file);
    let temp = site.path("temp").join(STORE);
    fs::create_dir_all(&temp).unwrap();
    fs::rename(&stored, temp.join(&file)).unwrap();
    fs::write(site.path("project").join(&file), id).unwrap();
    assert_eq!(field(&site.run(&["patch"], 1), "approval"), id);
    fs::write(&stored, "not our approval").unwrap();
    site.run(&["init", "--trust", id], 1);
    assert_eq!(fs::read(&stored).unwrap(), b"not our approval");
    assert_eq!(field(&site.run(&["patch"], 1), "approval"), id);
    site.texts(A, B);
}

/// A pipe can block after the first consent check. Change the manifest at that
/// boundary and verify the approved program cannot run with the new definition.
fn changed_while_reading() {
    let site = Site::new();
    site.profile("eof");
    site.manifest();
    site.authorize();
    struct Input<'a>(&'a Site, &'a [u8]);
    impl io::Read for Input<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            fs::write(self.0.path("project/Cargo.toml"), "[workspace]\n")?;
            self.1.read(buf)
        }
    }
    let mut args = crate::command::arguments(&["patch", "--project"]);
    args.push(site.path("project").into_os_string());
    let mut input = Input(&site, PATCH.as_bytes());
    let (answer, code) = start(
        &args,
        &process(&site.0.path),
        &mut input,
        &AtomicBool::new(false),
    );
    assert!(input.1.is_empty());
    assert_eq!(code, 1, "{answer}");
    assert!(answer.contains("consent"), "{answer}");
    site.texts(A, B);
    assert!(records(&site.store()).is_empty());
}

/// Discovery must not treat a project-local executable as a trusted sandbox.
fn sandbox() {
    let site = Site::new();
    let mut process = process(&site.0.path);
    let bin = site.path("project/tools");
    fs::create_dir(&bin).unwrap();
    let name = format!("codex{}", std::env::consts::EXE_SUFFIX);
    fs::copy(std::env::current_exe().unwrap(), bin.join(name)).unwrap();
    let (_, path) = process
        .variables
        .iter_mut()
        .find(|(name, _)| name == "PATH")
        .unwrap();
    *path = bin.into_os_string();
    let mut args = crate::command::arguments(&["init", "--project"]);
    args.push(site.path("project").into_os_string());
    let (answer, code) = start(&args, &process, &mut io::empty(), &AtomicBool::new(false));
    assert_eq!(code, 1, "{answer}");
    assert!(answer.contains("cannot supply its sandbox"), "{answer}");
    site.texts(A, B);

    let original = grant_original(&site);
    let client = site.path("private-client-bin");
    fs::create_dir(&client).unwrap();
    let name = format!("codex{}", std::env::consts::EXE_SUFFIX);
    fs::copy(std::env::current_exe().unwrap(), client.join(name)).unwrap();
    let (_, path) = process
        .variables
        .iter_mut()
        .find(|(name, _)| name == "PATH")
        .unwrap();
    *path = std::env::join_paths([client, site.path("bin")]).unwrap();
    changed_context(&site, &process, &site.path("project"), &original, "sandbox");
    accepted_original(&site);
}

/// Refuse changes to a runner before launch, then use a Rust executable in
/// place of npm to verify direct and delegated changes to ordinary source.
fn package_checks() {
    let site = Site::new();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--child", "stage-foreign"])
        .current_dir(site.path("bin"))
        .status()
        .unwrap();
    assert!(status.success());
    let check = check("proof", &["npm", "run", "test"], 60_000, &[]);
    let profile = format!(r#"{{"version":1,"name":"site","folders":["."],"checks":[{check}]}}"#);
    fs::write(site.path(PROFILE), profile).unwrap();
    let manifest = r#"{"scripts":{"test":"npm run stage","stage":"node sub/probe.js","prestage":"node sub/before.js"}}"#;
    fs::write(site.path("project/package.json"), manifest).unwrap();
    let original = "// before\r\n";
    for path in ["app.js", "sub/probe.js", "sub/before.js"] {
        fs::write(site.path(&format!("project/{path}")), original).unwrap();
    }
    site.authorize();
    let marker = site.path("project/.tried");
    let run = |text: &str| {
        let process = process(&site.0.path);
        let args = [
            "patch".into(),
            "--project".into(),
            site.path("project").into_os_string(),
        ];
        start(
            &args,
            &process,
            &mut text.as_bytes(),
            &AtomicBool::new(false),
        )
    };
    let edit = "*** Update File: app.js\n@@\n-// before\n+// after\n";
    for path in ["sub/probe.js", "sub/before.js"] {
        let other = edit.replace("app.js", path);
        let (answer, code) = run(&format!("*** Begin Patch\n{edit}{other}*** End Patch\n"));
        assert_eq!(code, 1, "{answer}");
        assert!(
            answer.contains("defines the checks") && answer.contains(path),
            "{answer}"
        );
        assert!(!marker.exists());
        assert_eq!(
            fs::read(site.path("project/app.js")).unwrap(),
            original.as_bytes()
        );
        let script = site.path(&format!("project/{path}"));
        assert_eq!(fs::read(&script).unwrap(), original.as_bytes());
        fs::write(&script, "// different\n").unwrap();
        assert!(site.run(&["patch"], 1).contains("consent"));
        assert!(!marker.exists());
        fs::write(script, original).unwrap();
    }
    let (answer, code) = run(&format!("*** Begin Patch\n{edit}*** End Patch\n"));
    assert_eq!(code, 0, "{answer}");
    assert!(marker.exists());
    assert_eq!(
        fs::read(site.path("project/app.js")).unwrap(),
        b"// after\r\n"
    );
    fs::remove_file(&marker).unwrap();
    delegated_package(&site);
    assert_eq!(
        fs::read(site.path("project/package.json")).unwrap(),
        manifest.as_bytes()
    );
}

/// After local consent, inject the two model replies only. The saved npm
/// command still runs the Rust stand-in in the actual project directory.
fn delegated_package(site: &Site) {
    use crate::command::{scripted, Site as Model};
    use std::cell::Cell;
    use zodchi_community::command::{execute, Mode};

    let model = Model::new("eof");
    let mut task = model.task(Mode::Do);
    task.project = site.path("project");
    task.files = ["sub/before.js", "app.js", "package.json", "sub/probe.js"]
        .map(str::to_owned)
        .to_vec();
    let mixed = r#"{"edits":[{"file":"app.js","start":1,"end":1,"lines":["bad"]},{"file":"sub/before.js","start":1,"end":1,"lines":["bad"]}]}"#;
    let good = r#"{"edits":[{"file":"app.js","start":1,"end":1,"lines":["// delegated"]}]}"#;
    let cancel = AtomicBool::new(false);
    let marker = site.path("project/.tried");
    for (last, expected) in [(r#"{"edits":[]}"#, 1), (good, 0)] {
        let asked = Cell::new(0);
        let replies = [mixed, last];
        let inner = scripted(&model, &replies, &asked);
        let (answer, code) = execute(&task, &mut io::empty(), &cancel, |delegated| {
            let mut setup = inner(delegated)?;
            setup.folders = vec![site.path("bin")];
            Ok(setup)
        });
        assert_eq!(code, expected, "{answer}");
        assert_eq!(asked.get(), 2);
        assert_eq!(marker.exists(), expected == 0);
        let read = answer["read_only"].as_array().unwrap();
        assert_eq!(read.len(), 3);
        for path in ["package.json", "sub/before.js", "sub/probe.js"] {
            assert!(read.iter().any(|file| file == path), "{answer}");
        }
        for path in ["sub/before.js", "sub/probe.js"] {
            assert_eq!(
                fs::read(site.path(&format!("project/{path}"))).unwrap(),
                b"// before\r\n"
            );
        }
        let source = if expected == 0 {
            "// delegated\r\n"
        } else {
            "// after\r\n"
        };
        assert_eq!(
            fs::read(site.path("project/app.js")).unwrap(),
            source.as_bytes()
        );
    }
}

/// Until it has a profile of its own, setup in a subfolder must respect
/// the parent's interrupted edit and lock, without retargeting the trial.
fn nested_init() {
    let site = Site::new();
    site.authorize();
    let nested = site.path("project/sub");
    fs::write(nested.join("Cargo.toml"), "[package]\nname = 'sub'\n").unwrap();
    fs::write(nested.join("a.rs"), A).unwrap();
    fs::write(nested.join("b.rs"), B).unwrap();
    let run = |words: &[&str], expected| {
        let (answer, code, read) = invoke(&site.0.path, words, "project/sub");
        assert_eq!((code, read), (expected, 0), "{answer}");
        answer
    };
    let before = run(&["init"], 0);
    let attempt = ["init", "--try", field(&before, "plan")];
    let record = site.kill();
    fs::write(site.path("project/b.rs"), "manual").unwrap();
    let blocked = run(&attempt, 1);
    assert!(blocked.contains("b.rs"), "{blocked}");
    assert!(record.exists());
    site.texts(A, "manual");
    assert!(!nested.join(".tried").exists());
    fs::write(site.path("project/b.rs"), NEW_B).unwrap();
    let restored = run(&["init"], 0);
    assert!(restored.contains(r#""recovered":["b.rs"]"#), "{restored}");
    assert!(restored.contains("recovered_project"), "{restored}");
    site.texts(A, B);
    assert!(!record.exists());
    let parent = zodchi_disk::open(&site.path("project")).unwrap();
    let store = zodchi_disk::open(&site.store()).unwrap();
    let guard = zodchi_community::world::lock(&parent, &store).unwrap();
    assert!(run(&attempt, 1).contains("another run"));
    assert!(!nested.join(".tried").exists());
    drop(guard);
    site.kill();
    let tried = run(&attempt, 0);
    assert!(tried.contains(BACK), "{tried}");
    assert_eq!(tried.matches(r#""trial":"passed""#).count(), 4, "{tried}");
    assert!(nested.join(".tried").exists());
    assert!(!site.path("project/.tried").exists());
    site.texts(A, B);
    run(&["init", "--write", field(&tried, "receipt")], 0);
    assert!(nested.join(".zodchi/profiles/project.json").is_file());
    assert!(site.path(PROFILE).is_file());
}

/// Even if originals match, an expired backup requires manual review.
/// The user needs its location and the file names, not their contents.
fn expired() {
    let site = Site::new();
    site.authorize();
    let record = site.kill();
    let text = fs::read_to_string(&record).unwrap();
    let (_, rest) = text.split_once(r#""at":"#).unwrap();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let expired = text.replace(&digits, "1");
    fs::write(&record, &expired).unwrap();
    for (a, b) in [(NEW_A, NEW_B), (A, B)] {
        fs::write(site.path("project/a.rs"), a).unwrap();
        fs::write(site.path("project/b.rs"), b).unwrap();
        let answer = site.run(&["patch"], 1);
        for part in [
            "expired",
            STORE,
            record.file_name().unwrap().to_str().unwrap(),
            "a.rs",
            "b.rs",
            "back up",
        ] {
            assert!(answer.contains(part), "{answer}");
        }
        assert!(!answer.contains("// before") && !answer.contains("// after"));
        assert_eq!(fs::read_to_string(&record).unwrap(), expired);
        site.texts(a, b);
    }
}

/// Preserve both records when the child profile is gone and there is no
/// unambiguous order in which to recover the overlapping projects.
fn overlapping() {
    let site = Site::new();
    site.authorize();
    let parent = site.kill();
    let before = fs::read(&parent).unwrap();
    let nested = site.path("project/sub");
    fs::write(nested.join("a.rs"), NEW_A).unwrap();
    fs::write(nested.join("b.rs"), NEW_B).unwrap();
    let child = {
        let root = zodchi_disk::open(&nested).unwrap();
        let store = zodchi_disk::open(&site.path("temp")).unwrap();
        let _lock = zodchi_community::world::lock(&root, &store).unwrap();
        let lock = fs::read_dir(site.path("temp"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        site.store().join(lock.file_name()).with_extension("undo")
    };
    fs::write(&child, &before).unwrap();
    let (answer, code, _) = invoke(&site.0.path, &["init"], "project/sub");
    assert_eq!(code, 1, "{answer}");
    assert!(answer.contains("both the parent"), "{answer}");
    for record in [&child, &parent] {
        assert_eq!(fs::read(record).unwrap(), before);
    }
    site.texts(NEW_A, NEW_B);
    assert_eq!(fs::read(nested.join("a.rs")).unwrap(), NEW_A.as_bytes());
    assert_eq!(fs::read(nested.join("b.rs")).unwrap(), NEW_B.as_bytes());
    site.run(&["init"], 0);
    let (answer, code, _) = invoke(&site.0.path, &["init"], "project/sub");
    assert_eq!(code, 0, "{answer}");
    assert!(answer.contains(BACK));
    assert_eq!(fs::read(nested.join("a.rs")).unwrap(), A.as_bytes());
    assert_eq!(fs::read(nested.join("b.rs")).unwrap(), B.as_bytes());
    assert!(records(&site.store()).is_empty());
}

/// A bundler's result is not a script that implements the check. Still
/// bind it when a hook uses it, and keep protecting every literal path.
fn build_output() {
    for hook in [false, true] {
        let site = Site::new();
        fs::remove_file(site.path(PROFILE)).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--child", "stage-foreign"])
            .current_dir(site.path("bin"))
            .status()
            .unwrap();
        assert!(status.success());
        let post = if hook {
            r#", "posttest":"node ./dist/app.js""#
        } else {
            ""
        };
        let scripts = format!(
            r#"{{"scripts":{{"test":"esbuild src/index.js --bundle --outfile=dist/app.js"{post}}}}}"#
        );
        let manifest = site.path("project/package.json");
        fs::write(&manifest, &scripts).unwrap();
        for name in ["project/src", "project/dist"] {
            fs::create_dir(site.path(name)).unwrap();
        }
        let source = site.path("project/src/index.js");
        fs::write(&source, "// source\n").unwrap();
        let preview = site.run(&["init"], 0);
        let trial = site.run(&["init", "--try", field(&preview, "plan")], 0);
        assert!(trial.contains(r#""trial":"passed""#), "{trial}");
        let output = site.path("project/dist/app.js");
        fs::write(&output, "// first output\n").unwrap();
        let write = ["init", "--write", field(&trial, "receipt")];
        if hook {
            assert!(site.run(&write, 1).contains("consent"));
            assert!(!site.path("project/.zodchi/profiles/project.json").exists());
            continue;
        }
        let saved = site.run(&write, 0);
        assert!(saved.contains(r#""authorized":true"#), "{saved}");
        fs::write(&output, "// rebuilt\n").unwrap();
        let answer = site.run(&["do", "edit"], 1);
        assert!(answer.contains("cancelled"), "{answer}");
        let project = zodchi_community::project::open(&site.path("project")).unwrap();
        assert!(project.editable(&["dist/app.js"]).is_err());
        fs::write(&source, "// different source\n").unwrap();
        assert!(site.run(&["patch"], 1).contains("consent"));
        fs::write(&source, "// source\n").unwrap();
        fs::write(&manifest, scripts.replace("app.js", "other.js")).unwrap();
        assert!(site.run(&["patch"], 1).contains("consent"));
    }
}

fn edt_unicode() {
    let site = Site::new();
    for name in [PROFILE, "project/a.rs", "project/b.rs"] {
        fs::remove_file(site.path(name)).unwrap();
    }
    let module = "src/Общие модули/Модуль API/Module.bsl";
    let other = "src/Документы/Заказ 1/ObjectModule.bsl";
    let old = "\u{feff}А = 1;\r\n// конец\n";
    let files = [
        (module, old),
        (other, "\u{feff}// другой модуль\nБ = 2;\n"),
        (".hidden/Тест.bsl", "// hidden"),
        (".zodchi/Служебный.bsl", "// protected"),
    ];
    let path = |name: &str| site.path("project").join(name);
    for (name, text) in files {
        fs::create_dir_all(path(name).parent().unwrap()).unwrap();
        fs::write(path(name), text).unwrap();
    }
    assert!(Command::new(std::env::current_exe().unwrap())
        .args(["--child", "stage-analyzer"])
        .current_dir(site.path("bin"))
        .status()
        .unwrap()
        .success());
    fs::write(site.path("bin/edt-config"), site.store().to_str().unwrap()).unwrap();
    let before = site.run(&["init"], 0);
    assert!(
        before.contains(r#""editable_files":2,"#) && before.contains(module),
        "{before}"
    );
    let tried = site.run(&["init", "--try", field(&before, "plan")], 0);
    assert!(tried.contains(r#""trial":"passed""#), "{tried}");
    let written = site.run(&["init", "--write", field(&tried, "receipt")], 0);
    assert!(written.contains(r#""authorized":true"#), "{written}");
    let patch = format!(
        "*** Begin Patch\n*** Update File: {module}\n@@\n-А = 1;\n+А = 3;\n*** End Patch\n"
    );
    let mut input = io::Cursor::new(patch.as_bytes());
    let (answer, code) = start(
        &crate::command::arguments(&["patch", "--project", path("").to_str().unwrap()]),
        &process(&site.0.path),
        &mut input,
        &AtomicBool::new(false),
    );
    assert_eq!(code, 0, "{answer}");
    assert!(
        answer.contains(r#""checks":["#) && !answer.contains(r#""checks":[]"#),
        "{answer}"
    );
    for (name, text) in files {
        let expected = if name == module {
            "\u{feff}А = 3;\r\n// конец\n"
        } else {
            text
        };
        assert_eq!(fs::read(path(name)).unwrap(), expected.as_bytes());
    }
}
