//! Offline replay of one successful Claude job through the v2 CLI with a synthetic Claude program.

use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LIMIT: Duration = Duration::from_secs(90);
static NEXT: AtomicU64 = AtomicU64::new(0);

const MOCK: &str = r#"import fs from 'node:fs'

const at = (name) => new URL(name, import.meta.url)
const args = process.argv.slice(2)
const say = (value) => process.stdout.write(JSON.stringify(value))

if (args[0] === '--version') {
  process.stdout.write('0.0.0 (mock)')
} else if (args[0] === 'auth' && args[1] === 'status') {
  say({ loggedIn: true, authMethod: 'claude.ai', apiProvider: 'firstParty', orgId: 'fake-org' })
} else if (args[0] === '-p') {
  for await (const chunk of process.stdin) void chunk
  fs.appendFileSync(at('./turns.log'), 'turn\n')
  const end = Date.now() + 60000
  while (!fs.existsSync(at('./release'))) {
    if (Date.now() > end || !fs.existsSync(at('./claude.mjs'))) process.exit(1)
    await new Promise((resolve) => setTimeout(resolve, 50))
  }
  say({ type: 'result', subtype: 'success', is_error: false, result: 'OK', usage: { input_tokens: 1, output_tokens: 1 } })
} else {
  process.exit(2)
}
"#;

fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{next}", std::process::id())
}

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "output is not JSON: {e}, stdout {}, stderr {}",
                self.stdout, self.stderr
            )
        })
    }

    fn assert_refused(&self) {
        assert!(
            matches!(self.code, Some(code) if code != 0 && code != 3),
            "code {:?}, stdout {}, stderr {}",
            self.code,
            self.stdout,
            self.stderr
        );
    }
}

struct Pending {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl Pending {
    fn finish(mut self) -> Output {
        let started = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() >= LIMIT {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("gateway process exceeded the test time limit");
            }
            thread::sleep(Duration::from_millis(20));
        };
        Output {
            code: status.code(),
            stdout: String::from_utf8_lossy(&fs::read(self.stdout).unwrap()).into_owned(),
            stderr: String::from_utf8_lossy(&fs::read(self.stderr).unwrap()).into_owned(),
        }
    }
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-next-replay-{}", unique()));
        fs::create_dir(&root).unwrap();
        for name in ["home", "user", "codex", "context"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(
            root.join("home").join("flow.json"),
            r#"{"claudeExperts":true}"#,
        )
        .unwrap();
        fs::write(root.join("claude.mjs"), MOCK).unwrap();
        fs::write(root.join("first.txt"), "first prompt").unwrap();
        fs::write(root.join("changed.txt"), "changed prompt").unwrap();
        Self { root }
    }

    fn spawn(&self, command: &str, extra: &[&str]) -> Pending {
        let id = unique();
        let stdout = self.root.join(format!("stdout-{id}"));
        let stderr = self.root.join(format!("stderr-{id}"));
        let roles = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("roles");
        let mut c = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"));
        c.env_clear();
        for name in [
            "PATH",
            "PATHEXT",
            "SystemRoot",
            "SystemDrive",
            "windir",
            "ComSpec",
            "TEMP",
            "TMP",
            "TMPDIR",
        ] {
            if let Some(value) = std::env::var_os(name) {
                c.env(name, value);
            }
        }
        let user = self.root.join("user");
        let child = c
            .arg(command)
            .arg("--context")
            .arg(self.root.join("context"))
            .args(["--key", "replay"])
            .args(extra)
            .current_dir(&self.root)
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.root)
            .env("ZODCHI_HOME", self.root.join("home"))
            .env("USERPROFILE", &user)
            .env("HOME", &user)
            .env("APPDATA", &user)
            .env("LOCALAPPDATA", &user)
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", roles)
            .env("ZODCHI_CLAUDE_BIN", self.root.join("claude.mjs"))
            .env("ZODCHI_CODEX_BIN", self.root.join("missing-codex"))
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        Pending {
            child,
            stdout,
            stderr,
        }
    }

    fn run(&self, prompt: &str, wait: &str, answer: bool) -> Pending {
        let prompt = self.root.join(prompt);
        let mut extra = vec![
            "--role",
            "text",
            "--provider",
            "claude",
            "--model",
            "sonnet",
            "--prompt",
            prompt.to_str().unwrap(),
            "--wait-sec",
            wait,
        ];
        if answer {
            extra.push("--answer");
        }
        self.spawn("run", &extra)
    }

    fn status(&self) -> Value {
        let output = self.spawn("status", &[]).finish();
        assert_eq!(output.code, Some(0), "{}", output.stderr);
        output.json()
    }

    fn turns(&self) -> usize {
        fs::read_to_string(self.root.join("turns.log"))
            .unwrap_or_default()
            .lines()
            .count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::write(self.root.join("release"), "");
        // A worker may still hold its folder for a moment on Windows.
        for _ in 0..50 {
            if fs::remove_dir_all(&self.root).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[test]
fn successful_job_is_replayed_with_one_model_attempt() {
    let fixture = Fixture::new();

    let first = fixture.run("first.txt", "0", false).finish();
    assert_eq!(first.code, Some(3), "{} {}", first.stdout, first.stderr);

    let started = Instant::now();
    while fixture.turns() == 0 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "model turn did not start: {}",
            fixture.status()
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fixture.status()["status"], "running");

    let early = fixture.run("first.txt", "0", true).finish();
    assert_eq!(early.code, Some(3), "{}", early.stderr);
    assert_eq!(early.stdout, "");
    fixture
        .run("changed.txt", "0", false)
        .finish()
        .assert_refused();

    let mut one = fixture.run("first.txt", "60", false);
    let mut two = fixture.run("first.txt", "60", false);
    thread::sleep(Duration::from_secs(1));
    assert!(one.child.try_wait().unwrap().is_none());
    assert!(two.child.try_wait().unwrap().is_none());
    fs::write(fixture.root.join("release"), "").unwrap();

    let one = one.finish();
    let two = two.finish();
    assert_eq!(one.code, Some(0), "{} {}", one.stdout, one.stderr);
    assert_eq!(two.code, Some(0), "{} {}", two.stdout, two.stderr);
    let done = one.json();
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["text"], "OK", "{done}");
    assert_eq!(two.json(), done);
    let status = fixture.status();
    assert_eq!(status["status"], "succeeded", "{status}");

    let replay = fixture.run("first.txt", "0", false).finish();
    assert_eq!(replay.code, Some(0), "{}", replay.stderr);
    assert_eq!(replay.json(), done);

    let answer = fixture.run("first.txt", "0", true).finish();
    assert_eq!(answer.code, Some(0), "{}", answer.stderr);
    assert_eq!(answer.stdout, "OK");

    fixture
        .run("changed.txt", "0", false)
        .finish()
        .assert_refused();
    thread::sleep(Duration::from_secs(1));
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.turns(), 1);
}

#[test]
fn image_job_reports_telemetry_and_is_not_dispatched_again() {
    const DRAIN: &str = "  for await (const chunk of process.stdin) void chunk\n";
    const ANSWER: &str = "  say({ type: 'result', subtype: 'success', is_error: false, result: 'OK', usage: { input_tokens: 1, output_tokens: 1 } })\n";
    const INSPECT: &str = r#"  let input = ''
  process.stdin.setEncoding('utf8')
  for await (const chunk of process.stdin) input += chunk
  const row = JSON.parse(input.trim())
  const content = row.message.content
  const flag = (name) => args[args.indexOf(name) + 1]
  if (
    flag('--input-format') !== 'stream-json' ||
    flag('--output-format') !== 'stream-json' ||
    row.type !== 'user' ||
    row.message.role !== 'user' ||
    content.length !== 2 ||
    content[0].type !== 'text' ||
    !content[0].text.includes('first prompt') ||
    content[1].type !== 'image' ||
    content[1].source.type !== 'base64' ||
    content[1].source.media_type !== 'image/png' ||
    content[1].source.data !== 'iVBORw0KGgpib2R5'
  ) process.exit(3)
"#;
    const STREAM: &str = r#"  say({ type: 'assistant', message: { model: 'claude-sonnet-mock' } })
  process.stdout.write('\n')
  say({ type: 'result', subtype: 'success', is_error: false, result: 'OK', usage: { input_tokens: 11, output_tokens: 7, cache_read_input_tokens: 3, cache_creation_input_tokens: 5 } })
"#;

    assert!(MOCK.contains(DRAIN) && MOCK.contains(ANSWER));
    let fixture = Fixture::new();
    let mock = MOCK.replace(DRAIN, INSPECT).replace(ANSWER, STREAM);
    fs::write(fixture.root.join("claude.mjs"), mock).unwrap();
    fs::write(fixture.root.join("release"), "").unwrap();
    let image = fixture.root.join("pixel.png");
    fs::write(&image, b"\x89PNG\r\n\x1a\nbody").unwrap();
    let prompt = fixture.root.join("first.txt");
    let run = |wait: &str| {
        fixture
            .spawn(
                "run",
                &[
                    "--role",
                    "text",
                    "--provider",
                    "claude",
                    "--model",
                    "sonnet",
                    "--prompt",
                    prompt.to_str().unwrap(),
                    // [Unverified CLI flag, check "--image" against the argument parser]
                    "--image",
                    image.to_str().unwrap(),
                    "--wait-sec",
                    wait,
                ],
            )
            .finish()
    };

    let first = run("60");
    assert_eq!(first.code, Some(0), "{} {}", first.stdout, first.stderr);
    let done = first.json();
    assert_eq!(done["status"], "succeeded", "{done}");
    assert_eq!(done["result"]["text"], "OK", "{done}");
    assert!(done["result"]["durationMs"].as_u64().is_some(), "{done}");
    assert_eq!(
        done["tokens"],
        serde_json::json!({
            "inputTokens": 11,
            "outputTokens": 7,
            "cachedInputTokens": 3,
            "cacheCreationInputTokens": 5
        }),
        "{done}"
    );
    assert_eq!(
        done["actualModels"],
        serde_json::json!(["claude-sonnet-mock"]),
        "{done}"
    );
    let status = fixture.status();
    assert_eq!(status["status"], "succeeded", "{status}");

    let replay = run("0");
    assert_eq!(replay.code, Some(0), "{}", replay.stderr);
    assert_eq!(replay.json(), done);
    thread::sleep(Duration::from_secs(1));
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.turns(), 1);
}
