use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const KEY: &str = "synthetic";
const JOB: &str = r#"{"key":"synthetic","status":"queued","createdAt":"2000-01-01T00:00:00.000Z","turnRequestedAt":null,"marker":"full-record"}"#;

struct Fixture {
    root: PathBuf,
    jobs: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "gateway-recovery-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        for dir in ["context", "home", "user", "codex", "roles"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        let context = fs::canonicalize(root.join("context")).unwrap();
        let digest = format!(
            "{:x}",
            <sha2::Sha256 as sha2::Digest>::digest(context.to_string_lossy().as_bytes())
        );
        let jobs = root.join("home").join("local-jobs").join(&digest[..16]);
        Self { root, jobs }
    }

    fn status(&self) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"))
            .args(["status", "--context"])
            .arg(self.root.join("context"))
            .args(["--key", KEY])
            .current_dir(self.root.join("context"))
            .env("ZODCHI_TEST_PRIVATE_ROOT", &self.root)
            .env("ZODCHI_HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("user"))
            .env("HOME", self.root.join("user"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", self.root.join("roles"))
            .env("ZODCHI_CODEX_BIN", self.root.join("missing-codex"))
            .env_remove("ZODCHI_AGENT")
            .env_remove("OPENAI_API_KEY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        compact(&String::from_utf8(output.stdout).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn assert_failed_once(name: &str, job: &str, lock: Option<&str>) {
    let fixture = Fixture::new(name);
    let dir = fixture.jobs.join(KEY);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("job.json"), job).unwrap();
    if let Some(lock) = lock {
        fs::write(dir.join("worker.lock"), lock).unwrap();
    }

    let first = fixture.status();
    for expected in [
        r#""key":"synthetic""#,
        r#""status":"failed""#,
        r#""marker":"full-record""#,
        r#""acceptedAt":null"#,
        r#""error":"No worker started for the job; the model was not asked and nothing was spent.""#,
    ] {
        assert!(first.contains(&compact(expected)), "{first}");
    }
    let final_job = fs::read_to_string(dir.join("final.json")).unwrap();
    assert_eq!(first, compact(&final_job));

    assert_eq!(fixture.status(), first);
    assert_eq!(
        fs::read_to_string(dir.join("final.json")).unwrap(),
        final_job
    );
    assert!(!dir.join("request.json").exists());
    assert_eq!(fs::read_dir(&fixture.jobs).unwrap().count(), 1);
}

#[test]
fn old_job_without_worker_becomes_failed() {
    assert_failed_once("never-started", JOB, None);
}

#[test]
fn interrupted_no_worker_settlement_becomes_failed() {
    let job = JOB.replace("queued", "running");
    assert_failed_once("none-lock", &job, Some(r#"{"none":true}"#));
}

#[test]
fn dead_worker_after_turn_request_stays_unknown() {
    let fixture = Fixture::new("dead-after-turn-request");
    let dir = fixture.jobs.join(KEY);
    fs::create_dir_all(&dir).unwrap();
    let job = JOB.replace("queued", "running").replace(
        r#""turnRequestedAt":null"#,
        r#""turnRequestedAt":"2000-01-01T00:00:01.000Z""#,
    );
    fs::write(dir.join("job.json"), job).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"))
        .arg("--version")
        .current_dir(fixture.root.join("context"))
        .env("ZODCHI_TEST_PRIVATE_ROOT", &fixture.root)
        .env("ZODCHI_HOME", fixture.root.join("home"))
        .env("USERPROFILE", fixture.root.join("user"))
        .env("HOME", fixture.root.join("user"))
        .env("CODEX_HOME", fixture.root.join("codex"))
        .env("ZODCHI_ROLES", fixture.root.join("roles"))
        .env("ZODCHI_CODEX_BIN", fixture.root.join("missing-codex"))
        .env_remove("ZODCHI_AGENT")
        .env_remove("OPENAI_API_KEY")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    drop(child);
    let lock = format!(r#"{{"pid":{pid}}}"#);
    fs::write(dir.join("worker.lock"), &lock).unwrap();

    let first = fixture.status();
    for expected in [
        r#""key":"synthetic""#,
        r#""status":"unknown""#,
        r#""turnRequestedAt":"2000-01-01T00:00:01.000Z""#,
        r#""marker":"full-record""#,
        r#""acceptedAt":null"#,
        r#""error":"The worker stopped after it set out to ask for the model turn; whether the turn ran is unknown.""#,
    ] {
        assert!(first.contains(&compact(expected)), "{first}");
    }
    let final_job = fs::read_to_string(dir.join("final.json")).unwrap();
    assert_eq!(first, compact(&final_job));

    assert_eq!(fixture.status(), first);
    assert_eq!(
        fs::read_to_string(dir.join("final.json")).unwrap(),
        final_job
    );
    assert_eq!(
        compact(&fs::read_to_string(dir.join("job.json")).unwrap()),
        first
    );
    assert_eq!(fs::read_to_string(dir.join("worker.lock")).unwrap(), lock);
    assert!(!dir.join("request.json").exists());
    assert_eq!(fs::read_dir(&fixture.jobs).unwrap().count(), 1);
}
