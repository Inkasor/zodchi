use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: Duration = Duration::from_secs(90);
const KEY: &str = "context-roles";
static NEXT: AtomicU64 = AtomicU64::new(0);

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

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else {
            files.push(path);
        }
    }
}

fn role_objects<'a>(value: &'a Value, found: &mut Vec<&'a Value>) {
    match value {
        Value::Object(map) => {
            if map.contains_key("instructions") {
                found.push(value);
            }
            for child in map.values() {
                role_objects(child, found);
            }
        }
        Value::Array(list) => {
            for child in list {
                role_objects(child, found);
            }
        }
        _ => {}
    }
}

struct Output {
    success: bool,
    stdout: String,
    stderr: String,
}

struct Fixture {
    root: PathBuf,
    /// A gateway copy in a release layout, run without ZODCHI_ROLES.
    packaged: Option<PathBuf>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-next-roles-{}", unique()));
        fs::create_dir(&root).unwrap();
        let fixture = Self {
            root,
            packaged: None,
        };
        for name in ["home", "user", "codex", "claude-config"] {
            fs::create_dir(fixture.root.join(name)).unwrap();
        }
        fixture.write("home/flow.json", r#"{"claudeExperts":true}"#);
        fixture.write("prompt.txt", "prompt");

        fixture.write_role(
            "shared/text.json",
            json!({
                "kind": "text",
                "mode": "expert",
                "model": "shared-model",
                "effort": "low",
                "frame": "frames/common/text.md"
            }),
        );
        fixture.write("shared/frames/common/text.md", "SHARED FRAME\n");

        fixture.write_role(
            "context/.zodchi/roles/text.json",
            json!({"extends": "text", "frame": "frames/local/deep/text.md"}),
        );
        fixture.write(
            "context/.zodchi/roles/frames/local/deep/text.md",
            "LOCAL FRAME\n",
        );
        fixture.write("context/.zodchi/facts.md", "REPOSITORY FACTS\n");

        fixture.write_role(
            "context/.codex/gateway/text.json",
            json!({"extends": "text", "frame": "decoy.md"}),
        );
        fixture.write("context/.codex/gateway/decoy.md", "DECOY FRAME\n");
        fixture.write("context/.codex/gateway/facts.md", "DECOY FACTS\n");
        fixture
    }

    fn program(&self) -> &Path {
        self.packaged
            .as_deref()
            .unwrap_or(Path::new(env!("CARGO_BIN_EXE_zodchi-gateway")))
    }

    fn package(&mut self, files: Option<Value>, beside_binary: bool) {
        let cli = format!("bin/zodchi-gateway{}", std::env::consts::EXE_SUFFIX);
        let program = self.root.join("package").join(&cli);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_zodchi-gateway"), &program).unwrap();

        let roles = if beside_binary {
            "package/bin/roles"
        } else {
            "package/roles"
        };
        self.write_role(
            &format!("{roles}/text.json"),
            json!({
                "kind": "text",
                "mode": "expert",
                "model": "shared-model",
                "effort": "low",
                "frame": "text.md"
            }),
        );
        self.write(&format!("{roles}/text.md"), "PACKAGED FRAME\n");

        let mut release = json!({"version": env!("CARGO_PKG_VERSION")});
        if let Some(files) = files {
            release["files"] = files;
        }
        let manifest = if beside_binary {
            format!("{roles}/release.json")
        } else {
            release["cli"] = json!(cli);
            "package/release.json".to_owned()
        };
        self.write_role(&manifest, release);
        self.packaged = Some(program);
    }

    fn write(&self, relative: &str, text: &str) {
        let file = self.root.join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn write_role(&self, relative: &str, role: Value) {
        self.write(relative, &role.to_string());
    }

    fn invoke(&self, arguments: &[OsString]) -> Output {
        let id = unique();
        let stdout = self.root.join(format!("stdout-{id}"));
        let stderr = self.root.join(format!("stderr-{id}"));
        let mut child = Command::new(self.program())
            .args(arguments)
            .current_dir(&self.root)
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.root)
            .env("ZODCHI_HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("user"))
            .env("HOME", self.root.join("user"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude-config"))
            .env_remove("ZODCHI_ROLES")
            .envs(
                self.packaged
                    .is_none()
                    .then(|| ("ZODCHI_ROLES", self.root.join("shared"))),
            )
            .env("ZODCHI_CLAUDE_BIN", self.root.join("missing-claude"))
            .env("ZODCHI_CODEX_BIN", self.root.join("missing-codex"))
            .env_remove("ZODCHI_AGENT")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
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

    fn run(&self, role: &str) -> Output {
        let mut a = args(&["run", "--context"]);
        a.push(self.root.join("context").into());
        a.extend(args(&[
            "--key",
            KEY,
            "--role",
            role,
            "--provider",
            "claude",
            "--model",
            "sonnet",
            "--effort",
            "medium",
            "--wait-sec",
            "10",
            "--prompt",
        ]));
        a.push(self.root.join("prompt.txt").into());
        self.invoke(&a)
    }

    fn await_failure(&self) {
        let mut a = args(&["status", "--context"]);
        a.push(self.root.join("context").into());
        a.extend(args(&["--key", KEY]));
        let started = Instant::now();
        loop {
            let output = self.invoke(&a);
            let status = serde_json::from_str::<Value>(output.stdout.trim()).ok();
            if status.is_some_and(|v| v["status"] == "failed") {
                return;
            }
            assert!(
                started.elapsed() < LIMIT,
                "job did not fail, stdout {}, stderr {}",
                output.stdout,
                output.stderr
            );
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn requests(&self) -> Vec<PathBuf> {
        let mut files = Vec::new();
        collect(&self.root.join("home"), &mut files);
        files.retain(|file| file.file_name().is_some_and(|n| n == "request.json"));
        files
    }

    fn assert_rejected(&self, role: &str, case: &str) -> Output {
        let output = self.run(role);
        assert!(!output.success, "{case}, {}", output.stdout);
        let mut published = Vec::new();
        collect(&self.root.join("home").join("local-jobs"), &mut published);
        assert!(published.is_empty(), "{case}, {published:?}");
        assert!(self.requests().is_empty(), "{case}");
        output
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn persisted_role(fixture: &Fixture) -> Value {
    let output = fixture.run("text");
    assert!(!output.success, "{}", output.stdout);
    let requests = fixture.requests();
    assert_eq!(
        requests.len(),
        1,
        "stdout {}, stderr {}",
        output.stdout,
        output.stderr
    );
    fixture.await_failure();

    let request: Value = serde_json::from_slice(&fs::read(&requests[0]).unwrap()).unwrap();
    let mut roles = Vec::new();
    role_objects(&request, &mut roles);
    assert_eq!(roles.len(), 1, "{request}");
    roles[0].clone()
}

#[test]
fn packaged_gateway_uses_bundled_roles_without_override() {
    let mut fixture = Fixture::new();
    fixture.package(None, false);

    let role = persisted_role(&fixture);
    assert_eq!(
        role["instructions"], "PACKAGED FRAME\n\nLOCAL FRAME\n\nREPOSITORY FACTS",
        "{role}"
    );
}

#[test]
fn packaged_gateway_rejects_a_bad_digest() {
    for beside_binary in [false, true] {
        let mut fixture = Fixture::new();
        let bad = "0".repeat(64);
        fixture.package(
            Some(json!({"text.json": bad, "text.md": bad})),
            beside_binary,
        );

        let output = fixture.assert_rejected("text", "bad digest");
        let said = format!("{}{}", output.stdout, output.stderr);
        assert!(
            said.contains("bundled role file text.json does not match release.json"),
            "{said}"
        );
    }
}

#[test]
fn persisted_request_holds_the_context_role() {
    let fixture = Fixture::new();

    let role = persisted_role(&fixture);
    assert_eq!(role["name"], "text", "{role}");
    assert_eq!(role["model"], "sonnet", "{role}");
    assert_eq!(role["effort"], "medium", "{role}");
    assert_eq!(
        role["instructions"], "SHARED FRAME\n\nLOCAL FRAME\n\nREPOSITORY FACTS",
        "{role}"
    );
}

#[test]
fn role_name_traversal_is_rejected_before_publication() {
    let fixture = Fixture::new();
    fixture.write_role(
        "context/.zodchi/text.json",
        json!({"kind": "text", "mode": "expert", "model": "sonnet", "effort": "medium"}),
    );

    fixture.assert_rejected("../text", "role name");
}

#[test]
fn extends_traversal_is_rejected_before_publication() {
    let fixture = Fixture::new();
    fixture.write_role(
        "text.json",
        json!({"kind": "text", "mode": "expert", "model": "sonnet", "effort": "medium"}),
    );
    fixture.write_role(
        "context/.zodchi/roles/text.json",
        json!({"extends": "../text"}),
    );

    fixture.assert_rejected("text", "extends");
}

#[test]
fn frame_traversal_is_rejected_before_publication() {
    for frame in ["../outside.md", "frames/../../outside.md"] {
        let local = Fixture::new();
        local.write("context/.zodchi/outside.md", "OUTSIDE FRAME");
        local.write_role(
            "context/.zodchi/roles/text.json",
            json!({"extends": "text", "frame": frame}),
        );
        local.assert_rejected("text", &format!("local frame {frame}"));

        let shared = Fixture::new();
        shared.write("outside.md", "OUTSIDE FRAME");
        shared.write_role(
            "shared/text.json",
            json!({
                "kind": "text",
                "mode": "expert",
                "model": "shared-model",
                "effort": "low",
                "frame": frame
            }),
        );
        shared.assert_rejected("text", &format!("shared frame {frame}"));
    }
}
