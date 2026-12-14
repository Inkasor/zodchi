use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: Duration = Duration::from_secs(90);
static NEXT: AtomicU64 = AtomicU64::new(0);

type Snapshot = BTreeMap<PathBuf, (Option<Vec<u8>>, Option<SystemTime>)>;

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{next}", std::process::id())
}

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

fn collect(dir: &Path, files: &mut Snapshot) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            let modified = fs::metadata(&path).and_then(|m| m.modified()).ok();
            files.insert(path.clone(), (fs::read(&path).ok(), modified));
        }
    }
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-next-jobs-{}", unique()));
        fs::create_dir(&root).unwrap();
        for name in ["home", "user", "codex"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(
            root.join("home").join("flow.json"),
            r#"{"claudeExperts":true}"#,
        )
        .unwrap();
        Self { root }
    }

    fn context(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn prompt(&self, name: &str, text: &str) -> PathBuf {
        let file = self.root.join(name);
        fs::write(&file, text).unwrap();
        file
    }

    fn invoke(&self, arguments: &[OsString]) -> Output {
        let id = unique();
        let stdout = self.root.join(format!("stdout-{id}"));
        let stderr = self.root.join(format!("stderr-{id}"));
        let roles = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("roles");
        let mut child = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"))
            .args(arguments)
            .current_dir(&self.root)
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.root)
            .env("ZODCHI_HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("user"))
            .env("HOME", self.root.join("user"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", roles)
            .env("ZODCHI_CLAUDE_BIN", self.root.join("missing-claude"))
            .env("ZODCHI_CODEX_BIN", self.root.join("missing-codex"))
            .env_remove("ZODCHI_AGENT")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() >= LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                panic!("gateway process exceeded the test time limit");
            }
            thread::sleep(Duration::from_millis(20));
        };
        Output {
            success: status.success(),
            stdout: String::from_utf8_lossy(&fs::read(stdout).unwrap()).into_owned(),
            stderr: String::from_utf8_lossy(&fs::read(stderr).unwrap()).into_owned(),
        }
    }

    fn status(&self, context: &Path, key: &str) -> Output {
        let mut a = args(&["status", "--context"]);
        a.push(context.into());
        a.extend(args(&["--key", key]));
        self.invoke(&a)
    }

    fn final_failure(&self, context: &Path, key: &str) -> Value {
        let output = self.status(context, key);
        let value: Value = serde_json::from_str(output.stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "status is not JSON: {e}, stdout {}, stderr {}",
                output.stdout, output.stderr
            )
        });
        assert_eq!(value["status"], "failed", "{value}");
        assert!(
            value["error"].as_str().is_some_and(|e| !e.is_empty()),
            "{value}"
        );
        value
    }

    fn journal(&self) -> Snapshot {
        let mut files = Snapshot::new();
        collect(&self.root.join("home").join("local-jobs"), &mut files);
        files
    }

    fn settled_journal(&self) -> Snapshot {
        let started = Instant::now();
        let mut previous = self.journal();
        loop {
            thread::sleep(Duration::from_millis(500));
            let current = self.journal();
            if !current.is_empty() && current == previous {
                return current;
            }
            assert!(
                started.elapsed() < Duration::from_secs(15),
                "job journal did not settle"
            );
            previous = current;
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_args(context: &Path, key: &str, prompt: &Path) -> Vec<OsString> {
    let mut a = args(&["run", "--context"]);
    a.push(context.into());
    a.extend(args(&[
        "--key",
        key,
        "--role",
        "text",
        "--provider",
        "claude",
        "--model",
        "sonnet",
        "--prompt",
    ]));
    a.push(prompt.into());
    a
}

fn with_wait(mut a: Vec<OsString>, seconds: &str) -> Vec<OsString> {
    a.extend(args(&["--wait-sec", seconds]));
    a
}

#[test]
fn compatibility_version_matches_shipping_product() {
    let fixture = Fixture::new();
    let output = fixture.invoke(&args(&["--version"]));
    assert!(output.success, "{}", output.stderr);
    assert_eq!(output.stdout, "zodchi-gateway 1.0.15\n");
}

#[test]
fn final_failure_is_durable_and_replay_does_not_rewrite_it() {
    let fixture = Fixture::new();
    let context = fixture.context("context");
    let prompt = fixture.prompt("prompt.txt", "first prompt");
    let request = with_wait(run_args(&context, "replay", &prompt), "60");

    let first = fixture.invoke(&request);
    assert!(!first.success, "{}", first.stdout);
    let done = fixture.final_failure(&context, "replay");
    let journal = fixture.settled_journal();

    let replay = fixture.invoke(&request);
    assert!(!replay.success, "{}", replay.stdout);
    assert_eq!(fixture.final_failure(&context, "replay"), done);
    assert_eq!(fixture.settled_journal(), journal);
}

#[test]
fn changed_prompt_with_same_key_is_rejected() {
    let fixture = Fixture::new();
    let context = fixture.context("context");
    let first = fixture.prompt("first.txt", "first prompt");
    let changed = fixture.prompt("changed.txt", "changed prompt");

    fixture.invoke(&with_wait(run_args(&context, "conflict", &first), "60"));
    let done = fixture.final_failure(&context, "conflict");
    let journal = fixture.settled_journal();

    let output = fixture.invoke(&with_wait(run_args(&context, "conflict", &changed), "60"));
    assert!(!output.success, "{}", output.stdout);
    assert_eq!(fixture.final_failure(&context, "conflict"), done);
    assert_eq!(fixture.settled_journal(), journal);
}

#[test]
fn contexts_are_isolated() {
    let fixture = Fixture::new();
    let one = fixture.context("one");
    let two = fixture.context("two");
    let first = fixture.prompt("first.txt", "first prompt");
    let second = fixture.prompt("second.txt", "second prompt");

    fixture.invoke(&with_wait(run_args(&one, "shared", &first), "60"));
    let done = fixture.final_failure(&one, "shared");
    let unseen = fixture.status(&two, "shared");
    assert!(!unseen.success, "{}", unseen.stdout);

    fixture.invoke(&with_wait(run_args(&two, "shared", &second), "60"));
    fixture.final_failure(&two, "shared");
    assert_eq!(fixture.final_failure(&one, "shared"), done);
}

#[test]
fn malformed_key_creates_no_job() {
    let fixture = Fixture::new();
    let context = fixture.context("context");
    let prompt = fixture.prompt("prompt.txt", "prompt");

    let output = fixture.invoke(&with_wait(run_args(&context, "../escape", &prompt), "1"));
    assert!(!output.success, "{}", output.stdout);
    let status = fixture.status(&context, "../escape");
    assert!(!status.success, "{}", status.stdout);
    assert!(fixture.journal().is_empty());
}

#[test]
fn invalid_wait_creates_no_job() {
    let fixture = Fixture::new();
    let context = fixture.context("context");
    let prompt = fixture.prompt("prompt.txt", "prompt");

    for wait in ["abc", "-1", "3601"] {
        let output = fixture.invoke(&with_wait(run_args(&context, "wait", &prompt), wait));
        assert!(!output.success, "wait {wait}, {}", output.stdout);
        assert!(fixture.journal().is_empty(), "wait {wait}");
    }
}

#[test]
fn duplicate_flags_create_no_job() {
    let fixture = Fixture::new();
    let context = fixture.context("context");
    let prompt = fixture.prompt("prompt.txt", "prompt");
    let mut request = with_wait(run_args(&context, "duplicate", &prompt), "1");
    request.extend(args(&["--key", "duplicate"]));

    let output = fixture.invoke(&request);
    assert!(!output.success, "{}", output.stdout);
    assert!(fixture.journal().is_empty());
}

#[test]
fn unknown_status_fails_without_creating_a_job() {
    let fixture = Fixture::new();
    let context = fixture.context("context");

    let output = fixture.status(&context, "unknown");
    assert!(!output.success, "{}", output.stdout);
    assert!(fixture.journal().is_empty());
}
