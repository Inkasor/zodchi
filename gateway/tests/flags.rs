//! Offline rejections of the CLI. No command here is meant to start a worker.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const QUESTIONS: &str = r#"[{"type":"predicate","name":"ok","instructions":"Is it offline?"}]"#;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zodchi-flags-{}-{nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let sandbox = Sandbox(dir);
        sandbox.file("prompt.txt", "offline");
        sandbox
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    fn file(&self, name: &str, text: &str) -> String {
        let path = self.path(name);
        fs::write(&path, text).unwrap();
        path
    }

    fn rejects(&self, args: &[&str], expected: &str) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"));
        command.args(args).current_dir(&self.0).env_clear();
        if let Some(value) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", value);
        }
        for name in [
            "ZODCHI_HOME",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
            "TMPDIR",
            "PATH",
        ] {
            command.env(name, &self.0);
        }
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?} {stderr}");
        assert!(output.stdout.is_empty(), "{args:?} {stderr}");
        assert!(stderr.contains(expected), "{args:?} {stderr}");
    }

    fn rejects_run(&self, role: &str, extra: &[&str], expected: &str) {
        let context = self.0.display().to_string();
        let prompt = self.path("prompt.txt");
        let mut args = vec![
            "run",
            "--context",
            &context,
            "--key",
            "flags",
            "--role",
            role,
            "--prompt",
            &prompt,
        ];
        if !extra.contains(&"--wait-sec") {
            args.extend(["--wait-sec", "0"]);
        }
        args.extend_from_slice(extra);
        self.rejects(&args, expected);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn shipping(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("roles")
        .join(name)
        .display()
        .to_string()
}

#[test]
fn work_and_fast_roles_are_refused() {
    let s = Sandbox::new();
    let work = s.file(
        "work.json",
        r#"{"mode":"work","model":"gpt-6.1-terra","effort":"medium","sandbox":"read-only"}"#,
    );
    let fast = s.file(
        "fast.json",
        r#"{"mode":"expert","model":"gpt-6.1-terra","effort":"medium","fast":true}"#,
    );
    for role in [&work, &fast] {
        s.rejects_run(role, &[], "only standard expert requests are supported");
    }
}

#[test]
fn decisions_without_paid_are_refused() {
    let s = Sandbox::new();
    let questions = s.file("questions.json", QUESTIONS);
    s.rejects_run(
        &shipping("decisions.json"),
        &["--questions", &questions],
        "paid",
    );
}

#[test]
fn missing_or_malformed_questions_are_refused() {
    let s = Sandbox::new();
    let role = shipping("decisions.json");
    // Without --paid, so the refusal may name either fault.
    s.rejects_run(&role, &[], "");
    // The text of a file error depends on the system.
    s.rejects_run(&role, &["--questions", &s.path("absent.json")], "");
    for (text, expected) in [
        ("not json", "invalid questions"),
        ("{}", "questions is a list of"),
        ("[]", "questions is a list of"),
        (
            r#"[{"type":"predicate","name":"ok"}]"#,
            "instructions are required",
        ),
    ] {
        let questions = s.file("questions.json", text);
        s.rejects_run(&role, &["--questions", &questions], expected);
    }
}

#[test]
fn invalid_run_flags_are_refused() {
    let s = Sandbox::new();
    let role = shipping("text.json");
    for provider in ["other", "claude"] {
        s.rejects_run(
            &role,
            &["--provider", provider],
            "invalid provider or missing model",
        );
    }
    s.rejects_run(&role, &["--wait-sec", "3601"], "invalid wait");
    s.rejects_run(&role, &["--unknown"], "unknown gateway option");
    s.rejects_run(&role, &["--key", "again"], "duplicate option");
    s.rejects_run(&role, &["--model"], "missing option value");
}

#[test]
fn incorrect_work_flags_are_refused() {
    let s = Sandbox::new();
    let context = s.0.display().to_string();
    let image = s.file("image.png", "offline");
    let base = ["work", "--context", &context, "--key", "flags"];
    for extra in [
        &["--answer"][..],
        &["--paid"][..],
        &["--wait-sec", "0"][..],
        &["--image", &image][..],
    ] {
        let mut args = base.to_vec();
        args.extend_from_slice(extra);
        s.rejects(&args, "unexpected worker arguments");
    }
    s.rejects(&["work", "--context", &context], "context and key required");
    s.rejects(&["work", "--key", "flags"], "context and key required");
}
