use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

const LAUNCH: &[&str] = &["run", "--role", "text"];
const KEY: &str = "synthetic";
const DIGEST: &str = "103f5fa0b09964af288f62c4a77c1f80c222cc6dcd2f100c496b5eeb6248a03e";
const PROMPT: &str = "Print exactly ZODCHI-KEY-OK without punctuation or additional text.";
const ANSWER: &str = "ZODCHI-KEY-OK";

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "gateway-legacy-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        for dir in ["context", "home", "user", "codex", "bin"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        Self { root }
    }

    fn parents(&self) -> [PathBuf; 2] {
        let context = fs::canonicalize(self.root.join("context")).unwrap();
        let hash = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(context.to_string_lossy().as_bytes())
        );
        let jobs = self.root.join("home").join("local-jobs");
        [jobs.join(&hash), jobs.join(&hash[..16])]
    }

    fn launch(&self, prompt: &str) -> Output {
        let prompt_file = self.root.join("prompt.txt");
        fs::write(&prompt_file, format!("{prompt}\n")).unwrap();
        let roles = Path::new(env!("CARGO_MANIFEST_DIR")).join("../roles");
        Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"))
            .args(LAUNCH)
            .arg("--context")
            .arg(self.root.join("context"))
            .args(["--key", KEY, "--model", "sonnet", "--provider", "claude"])
            .args(["--effort", "medium", "--prompt"])
            .arg(&prompt_file)
            .arg("--answer")
            .current_dir(self.root.join("context"))
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.root)
            .env("ZODCHI_HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("user"))
            .env("HOME", self.root.join("user"))
            .env("APPDATA", self.root.join("user"))
            .env("LOCALAPPDATA", self.root.join("user"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", roles)
            .env("ZODCHI_CODEX_BIN", self.root.join("missing-codex"))
            .env("ZODCHI_CLAUDE_BIN", self.root.join("missing-claude"))
            .env("PATH", self.root.join("bin"))
            .env_remove("ZODCHI_AGENT")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_answer(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), ANSWER);
}

fn save_final(dir: &Path, answer: &str) -> String {
    fs::create_dir_all(dir).unwrap();
    let job = format!(
        r#"{{"key":"{KEY}","status":"succeeded","requestSha256":"{DIGEST}","acceptedAt":null,"result":{{"text":"{answer}"}}}}"#
    );
    fs::write(dir.join("final.json"), &job).unwrap();
    job
}

fn assert_legacy_answer(hash_len: usize) {
    let fixture = Fixture::new(&hash_len.to_string());
    let [full, short] = fixture.parents();
    let parent = if hash_len == 64 { full } else { short };
    let jobs = parent.parent().unwrap().to_path_buf();
    let dir = parent.join(KEY);
    let final_job = save_final(&dir, ANSWER);

    assert_answer(&fixture.launch(PROMPT));
    let changed = fixture.launch(&format!("{PROMPT} Changed."));
    assert!(!changed.status.success());
    assert_answer(&fixture.launch(PROMPT));

    assert_eq!(
        fs::read_to_string(dir.join("final.json")).unwrap(),
        final_job
    );
    assert!(!dir.join("request.json").exists());
    assert_eq!(fs::read_dir(&jobs).unwrap().count(), 1);
}

#[test]
fn legacy_full_context_hash_returns_saved_answer() {
    assert_legacy_answer(64);
}

#[test]
fn legacy_short_context_hash_returns_saved_answer() {
    assert_legacy_answer(16);
}

#[test]
fn short_only_key_is_read_when_both_parents_exist() {
    let fixture = Fixture::new("short-only");
    let [full, short] = fixture.parents();
    fs::create_dir_all(&full).unwrap();
    save_final(&short.join(KEY), ANSWER);

    assert_answer(&fixture.launch(PROMPT));
    assert!(!full.join(KEY).exists());
}

#[test]
fn full_key_wins_when_both_keys_exist() {
    let fixture = Fixture::new("both-keys");
    let [full, short] = fixture.parents();
    save_final(&full.join(KEY), ANSWER);
    save_final(&short.join(KEY), "WRONG-SHORT-ANSWER");

    assert_answer(&fixture.launch(PROMPT));
}

#[test]
fn new_key_is_stored_in_existing_full_parent() {
    let fixture = Fixture::new("new-key");
    let [full, short] = fixture.parents();
    fs::create_dir_all(&full).unwrap();
    fs::create_dir_all(&short).unwrap();

    assert!(!fixture.launch(PROMPT).status.success());
    assert!(full.join(KEY).join("job.json").is_file());
    assert!(!short.join(KEY).exists());
}
