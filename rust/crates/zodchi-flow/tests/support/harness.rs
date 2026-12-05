//! Process backend for workflow scenarios.
// Each integration test target includes this module and uses a different subset of the API.
#![allow(dead_code)]

use serde_json::{json, Value};
use std::{
    collections::HashMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};
use zodchi_flow::journal::new_run_id;
use zodchi_flow_engine::checks;

#[path = "fixture_binaries.rs"]
pub(crate) mod fixture_binaries;

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

fn private_root(tag: &str) -> PathBuf {
    let temp = env::temp_dir().canonicalize().unwrap();
    assert!(
        !temp.starts_with(checkout().canonicalize().unwrap()),
        "test temp directory is inside the checkout"
    );
    let root = env::temp_dir().join(format!("zodchi-{tag}-{}", new_run_id()));
    fs::create_dir(&root).unwrap();
    for dir in ["home", "zodchi", "slot", "codex/fake-flow", "tmp"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    root
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            assert!(
                kind.is_file(),
                "not a regular file: {}",
                entry.path().display()
            );
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

thread_local! {
    /// The fixture root of the last command this test thread started, for failure diagnostics.
    static LAST_ROOT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The end of every check log under the fixture's Zodchi home, for a failure message.
fn check_log_tails() -> String {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "log") {
                found.push(path);
            }
        }
    }
    let Some(root) = LAST_ROOT.with(|root| root.borrow().clone()) else {
        return String::new();
    };
    let mut found = Vec::new();
    walk(&root.join("zodchi").join("flows"), &mut found);
    found
        .iter()
        .map(|path| {
            let text = fs::read_to_string(path).unwrap_or_default();
            let skip = text.chars().count().saturating_sub(1500);
            let tail: String = text.chars().skip(skip).collect();
            format!("--- {} ---\n{tail}", path.display())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn command(repo: &Path, program: &Path) -> Command {
    let root = repo.parent().unwrap();
    LAST_ROOT.with(|last| *last.borrow_mut() = Some(root.to_path_buf()));
    let mut command = Command::new(program);
    command.current_dir(repo).env_clear();
    // Keep executable discovery and the platform shell, not the caller's accounts or configuration.
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        // MSVC tool discovery reads the Visual Studio instances under ProgramData; without it rustc
        // falls back to the first `link` on PATH (Git for Windows ships a coreutils one).
        "ProgramData",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "CARGO_HOME",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    // A scenario whose checks start the real rustfmt or cargo finds the toolchain through the caller's
    // Rust installation, not through the private home below.
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let home = Path::new(&home);
        if env::var_os("RUSTUP_HOME").is_none() {
            command.env("RUSTUP_HOME", home.join(".rustup"));
        }
        if env::var_os("CARGO_HOME").is_none() {
            command.env("CARGO_HOME", home.join(".cargo"));
        }
    }
    // The engine appends every Git start of the scenario to this file.
    command.env("ZODCHI_GIT_TRACE", root.join("git-trace.jsonl"));
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
    ] {
        command.env(key, root.join("home"));
    }
    for key in ["TMPDIR", "TEMP", "TMP"] {
        command.env(key, root.join("tmp"));
    }
    command
        .env("ZODCHI_HOME", root.join("zodchi"))
        .env("CODEX_HOME", root.join("codex"))
        .env("ZODCHI_CHECK_SLOT_DIR", root.join("slot"))
        .env("ZODCHI_ROLES", root.join("roles"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("missing-gitconfig"))
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
        .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
    command
}

pub(crate) fn git(repo: &Path, args: &[&str]) -> String {
    let output = command(repo, Path::new("git")).args(args).output().unwrap();
    Out::from(output)
        .expect_code(0)
        .stdout
        .trim_end()
        .to_owned()
}

pub(crate) struct Template {
    repo: PathBuf,
}

impl Template {
    pub(crate) fn prepared(seed: &str, build: fn(&Path)) -> &'static Self {
        static TEMPLATES: OnceLock<Mutex<HashMap<String, &'static OnceLock<Template>>>> =
            OnceLock::new();
        let slot = {
            let map = TEMPLATES.get_or_init(Mutex::default);
            let mut templates = map.lock().unwrap();
            *templates
                .entry(seed.to_owned())
                .or_insert_with(|| Box::leak(Box::new(OnceLock::new())))
        };
        slot.get_or_init(|| {
            let repo = private_root("template").join("repo");
            fs::create_dir(&repo).unwrap();
            fs::write(
                repo.parent().unwrap().join("missing-gitconfig"),
                "[maintenance]\n\tautoDetach = false\n",
            )
            .unwrap();
            build(&repo);
            Self { repo }
        })
    }
}

pub(crate) struct Scenario {
    root: PathBuf,
    repo: PathBuf,
    brief: PathBuf,
}

impl Scenario {
    pub(crate) fn copy_from(template: &Template, brief: &str) -> Self {
        let root = private_root("scenario");
        let scenario = Self {
            repo: root.join("repo"),
            brief: root.join("brief.md"),
            root,
        };
        copy_tree(&template.repo, scenario.repo());
        copy_tree(&checkout().join("roles"), &scenario.root.join("roles"));
        fs::write(scenario.root.join("codex/fake-auth.json"), "{}").unwrap();
        fs::write(scenario.brief(), brief).unwrap();
        scenario
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn repo(&self) -> &Path {
        &self.repo
    }

    pub(crate) fn brief(&self) -> &Path {
        &self.brief
    }

    pub(crate) fn git(&self, args: &[&str]) -> String {
        git(self.repo(), args)
    }

    pub(crate) fn answer(&self, step: &str, response: Value) {
        let filename = format!("{}.json", step.replace(' ', "-"));
        fs::write(
            self.root.join("codex/fake-flow").join(filename),
            response.to_string(),
        )
        .unwrap();
    }

    pub(crate) fn writer(&self, step: &str, text: &str) {
        self.answer(
            step,
            json!({"status":"done", "flowWrites":{"code.txt":text}, "summary":"Edited",
            "criteria":[], "questions":[], "changedFiles":[], "checks":[]}),
        );
    }

    pub(crate) fn patch(&self, step: &str, before: &str, after: &str) {
        let mut child = command(self.repo(), Path::new("git"))
            .args(["hash-object", "--no-filters", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(before.as_bytes())
            .unwrap();
        let blob = Out::from(child.wait_with_output().unwrap())
            .expect_code(0)
            .stdout;
        self.answer(step, json!({"status":"done", "summary":"Edited", "unverified":[], "questions":[],
            "changes":[{"op":"modify", "path":"code.txt", "from":null, "baseBlob":blob.trim(), "content":after, "edits":null}]}));
    }

    pub(crate) fn review(&self, round: u32, approved: bool) {
        let (verdict, findings) = if approved {
            ("approved", vec![])
        } else {
            (
                "changes_requested",
                vec![
                    json!({"id":"F1", "severity":"important", "location":"code.txt:1",
                "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}),
                ],
            )
        };
        self.answer(
            &format!("review {round}"),
            json!({"verdict":verdict, "summary":"Reviewed",
            "findings":findings, "notVerified":[], "gaps":[]}),
        );
    }

    pub(crate) fn cli(&self) -> Command {
        let binaries = fixture_binaries::binaries();
        let mut cli = command(self.repo(), &binaries.cli);
        cli.env("ZODCHI_CODEX_BIN", &binaries.flow_codex);
        cli
    }

    pub(crate) fn invoke(&self, args: &[&str]) -> Out {
        self.cli().args(args).output().unwrap().into()
    }

    pub(crate) fn start(&self, workflow: &str, args: Value) -> Out {
        let file = self.root.join("args.json");
        fs::write(&file, args.to_string()).unwrap();
        self.invoke(&["flow", workflow, "--args", file.to_str().unwrap()])
    }

    pub(crate) fn reply(&self, id: &str, text: &str) -> Out {
        let file = self.root.join("reply.txt");
        fs::write(&file, text).unwrap();
        self.invoke(&["flow", "reply", id, "--file", file.to_str().unwrap()])
    }

    pub(crate) fn resume(&self, id: &str) -> Out {
        self.invoke(&["flow", "code-package", "--resume", id])
    }

    pub(crate) fn resume_with_cut(&self, id: &str, point: &str) -> Out {
        self.cli()
            .args(["flow", "code-package", "--resume", id])
            .env("ZODCHI_FLOW_CUT", point)
            .output()
            .unwrap()
            .into()
    }

    pub(crate) fn status(&self, id: &str) -> Out {
        self.invoke(&["flow", "status", id])
    }

    pub(crate) fn events(&self, id: &str) -> Vec<Value> {
        rows(&self.root.join("zodchi/flows").join(id).join("events.jsonl"))
    }

    pub(crate) fn turns(&self) -> Vec<Value> {
        rows(&self.root.join("codex/fake-turns.jsonl"))
    }

    /// Git processes the engine has started in this scenario so far. A request to the long-lived object reader
    /// is not a start.
    pub(crate) fn git_starts(&self) -> usize {
        rows(&self.root.join("git-trace.jsonl"))
            .iter()
            .filter(|row| row.get("via").is_none())
            .count()
    }

    /// The most frequent Git commands started in this scenario, for a budget failure message.
    pub(crate) fn git_start_summary(&self) -> String {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for row in rows(&self.root.join("git-trace.jsonl")) {
            if row.get("via").is_none() {
                let words = row["git"].as_array().map_or_else(
                    || row["git"].to_string(),
                    |args| {
                        args.iter()
                            .filter_map(Value::as_str)
                            .filter(|arg| !arg.starts_with('-') && !arg.contains('='))
                            .take(2)
                            .collect::<Vec<_>>()
                            .join(" ")
                    },
                );
                *counts.entry(words).or_default() += 1;
            }
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        counts
            .iter()
            .take(15)
            .map(|(command, count)| format!("{count} {command}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn rows(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

impl Drop for Scenario {
    fn drop(&mut self) {
        // Measuring only: a caller that names a trace file gets every scenario's Git starts appended to it.
        if let Some(file) = env::var_os("ZODCHI_GIT_TRACE") {
            if let Ok(text) = fs::read(self.root.join("git-trace.jsonl")) {
                if let Ok(mut out) = fs::OpenOptions::new().create(true).append(true).open(file) {
                    let _ = out.write_all(&text);
                }
            }
        }
        if thread::panicking() {
            if let Some(path) = self.root.to_str() {
                let _ = writeln!(std::io::stderr(), "Scenario directory retained: {}", path);
            } else {
                let _ = writeln!(
                    std::io::stderr(),
                    "Scenario directory retained: {:?}",
                    self.root
                );
            }
            return;
        }
        for _ in 0..3 {
            checks::remove(&self.root);
            if !self.root.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        checks::remove(&self.root);
    }
}

pub(crate) struct Out {
    pub(crate) code: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl From<Output> for Out {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl Out {
    pub(crate) fn expect_code(self, expected: i32) -> Self {
        assert_eq!(
            self.code,
            expected,
            "stdout: {}\nstderr: {}\ncheck logs:\n{}",
            self.stdout,
            self.stderr,
            check_log_tails()
        );
        self
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| {
            panic!(
                "invalid JSON: {error}\nstdout: {}\nstderr: {}",
                self.stdout, self.stderr
            )
        })
    }
}
