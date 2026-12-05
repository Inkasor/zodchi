use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use zodchi_flow_engine::{checks, journal, verify::release::Target};

const CHILD_ARGS: &str = "ZODCHI_RELEASE_GATE_FIXTURE_ARGS";
const CUT_AFTER_FIRST: &str = "verify project.levels.release #1";
const FIRST: &str =
    r#"git rev-parse HEAD > first.txt && read -r head < first.txt && printf '%s\n' "$head""#;
const SECOND: &str = "test -f first.txt";

// Exercise the same Flow dispatcher as the CLI in a disposable process so
// crash injection and fixture environment do not affect the test harness.
#[test]
fn release_cli_process() {
    let Ok(args) = std::env::var(CHILD_ARGS) else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let response = match zodchi_flow::cli(&args) {
        Ok(exit) => json!({ "code": exit.code, "result": exit.result }),
        Err(error) => json!({ "code": 2, "error": error.0 }),
    };
    println!("release-fixture {response}");
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new(release: Value) -> Self {
        let root = checks::temp_dir("test", "release").unwrap();
        let repo = root.join("repo");
        let home = root.join("flow");
        for dir in [repo.join(".zodchi"), root.join("user"), root.join("slot")] {
            fs::create_dir_all(dir).unwrap();
        }
        let fixture = Self { root, repo, home };
        fixture.git(&["init", "--quiet", "--template=", "-b", "main"]);
        fixture.policy(release);
        fixture.git(&["commit", "-qm", "Trusted policy"]);
        fixture.trust_head();
        fixture.git(&["commit", "--allow-empty", "-qm", "Release candidate"]);
        fixture
    }

    fn policy(&self, release: Value) {
        fs::write(self.repo.join(".zodchi/verify.json"), json!({
            "checks": ["exit 0"],
            "full": { "run": "local", "commands": ["printf 'packaged\\n'"] },
            "levels": {
                "version": 1,
                "package": ["false"],
                "integration": { "areas": [], "fallback": { "cargo": [], "e2e": ["fake"], "commands": ["false"] } },
                "release": release,
            },
        }).to_string()).unwrap();
        self.git(&["add", "--force", "--", ".zodchi/verify.json"]);
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("ZODCHI_HOME", &self.home)
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("HOME", self.root.join("user"))
            .env("USERPROFILE", self.root.join("user"))
            .env("GIT_CONFIG_GLOBAL", self.root.join("nonexistent-config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Release fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_NAME", "Release fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_INDEX_FILE",
            "ZODCHI_FLOW_CUT",
            CHILD_ARGS,
        ] {
            command.env_remove(key);
        }
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn trust_head(&self) {
        self.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        self.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ]);
    }

    fn child(&self, args: &[&str], cut: Option<&str>) -> Output {
        let mut command = self.command(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "release_gate::release_cli_process",
                "--nocapture",
            ])
            .env(CHILD_ARGS, json!(args).to_string());
        if let Some(point) = cut {
            command.env("ZODCHI_FLOW_CUT", point);
        }
        command.output().unwrap()
    }

    fn cli(&self, args: &[&str]) -> Value {
        let output = self.child(args, None);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let line = stdout
            .lines()
            .find_map(|line| line.strip_prefix("release-fixture "))
            .unwrap_or_else(|| panic!("{stdout}"));
        serde_json::from_str(line).unwrap()
    }

    fn target(&self, commit: &str) -> Target {
        Target::resolve(commit, Some(&self.repo)).unwrap()
    }

    fn events(&self, id: &str) -> Vec<Value> {
        journal::Journal::open(&self.home, id)
            .unwrap()
            .0
            .snapshot()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_id(result: &Value) -> &str {
    result["result"]["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("{result}"))
}

#[test]
fn release_reuses_only_the_exact_passing_commit_and_policy() {
    let fixture = Fixture::new(json!({ "run": "local", "commands": [FIRST, SECOND] }));
    let original = fixture.git(&["rev-parse", "HEAD"]);
    let tree = fixture.git(&["rev-parse", "HEAD^{tree}"]);
    // Candidate policy edits cannot supply the actual release commands.
    fixture.policy(json!({ "run": "local", "commands": ["exit 99"] }));
    fixture.git(&["commit", "-qm", "Candidate policy change"]);
    let passed = fixture.cli(&["verify", "HEAD", "--release"]);
    assert_eq!(passed["code"], 0, "{passed}");
    let id = run_id(&passed);
    let target = fixture.target("HEAD");
    let receipt = target.require_receipt(&fixture.home, id).unwrap();
    assert_eq!(receipt.to_json(), passed["result"]["releaseReceipt"]);
    assert_eq!(
        receipt
            .outcomes
            .iter()
            .map(|row| row.command.as_str())
            .collect::<Vec<_>>(),
        [FIRST, SECOND]
    );
    assert_eq!(
        fs::read_to_string(&receipt.outcomes[0].log).unwrap().trim(),
        receipt.commit
    );
    assert_eq!(
        receipt.policy_commit,
        fixture.git(&["rev-parse", "refs/remotes/origin/HEAD"])
    );
    assert_eq!(
        receipt.policy_blob,
        fixture.git(&["rev-parse", "refs/remotes/origin/HEAD:.zodchi/verify.json"])
    );
    let events = fixture.events(id);
    assert_eq!(fixture.cli(&["verify", "HEAD", "--release"]), passed);
    assert_eq!(fixture.events(id), events);

    fixture.git(&[
        "commit",
        "--allow-empty",
        "-qm",
        "Squashed commit with the same tree",
    ]);
    assert_eq!(fixture.git(&["rev-parse", "HEAD^{tree}"]), receipt.tree);
    assert_ne!(fixture.git(&["rev-parse", "HEAD"]), receipt.commit);
    assert!(fixture
        .target("HEAD")
        .require_receipt(&fixture.home, id)
        .is_err());
    let squash = fixture.cli(&["verify", "HEAD", "--release"]);
    assert_eq!(squash["code"], 0, "{squash}");
    assert_ne!(run_id(&squash), id);

    fixture.git(&["update-ref", "refs/remotes/origin/main", &original]);
    assert_eq!(
        fixture.git(&["rev-parse", "refs/remotes/origin/HEAD^{tree}"]),
        tree
    );
    assert!(fixture
        .target(&receipt.commit)
        .require_receipt(&fixture.home, id)
        .is_err());
    let new_policy = fixture.cli(&["verify", &receipt.commit, "--release"]);
    assert_eq!(new_policy["code"], 0, "{new_policy}");
    assert_ne!(run_id(&new_policy), id);

    fixture.git(&["update-ref", "refs/remotes/origin/main", &receipt.commit]);
    assert!(fixture
        .target(&receipt.commit)
        .require_receipt(&fixture.home, id)
        .is_err());
    let changed_policy = fixture.cli(&["verify", &receipt.commit, "--release"]);
    assert_eq!(
        changed_policy["result"]["commands"][0]["exitCode"], 99,
        "{changed_policy}"
    );
}

#[test]
fn red_and_ordinary_results_cannot_authorize_a_release() {
    let fixture = Fixture::new(json!({ "run": "local", "commands": ["exit 7", "exit 0"] }));
    let refused = fixture.cli(&["verify", "HEAD", "--release", "--args", "not-read.json"]);
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("committed release policy"));
    let ordinary = fixture.cli(&["verify", "HEAD"]);
    assert_eq!(ordinary["code"], 0, "{ordinary}");
    assert!(ordinary["result"].get("releaseReceipt").is_none());
    let target = fixture.target("HEAD");
    assert!(target
        .require_receipt(&fixture.home, run_id(&ordinary))
        .is_err());
    assert!(target
        .require_receipt(&fixture.home, "missing-run")
        .is_err());

    let red = fixture.cli(&["verify", "HEAD", "--release"]);
    assert_eq!(red["code"], 2, "{red}");
    assert_eq!(red["result"]["verdict"], "failed");
    assert_eq!(red["result"]["commands"][0]["exitCode"], 7);
    assert_eq!(red["result"]["commands"][1]["exitCode"], 0);
    assert!(red["result"].get("releaseReceipt").is_none());
    assert!(target.require_receipt(&fixture.home, run_id(&red)).is_err());
}

#[test]
fn missing_release_receipt_and_required_ci_fail_closed() {
    let fixture = Fixture::new(json!({ "run": "local", "commands": ["exit 0"] }));
    let passed = fixture.cli(&["verify", "HEAD", "--release"]);
    let id = run_id(&passed);
    let (journal, _) = journal::Journal::open(&fixture.home, id).unwrap();
    let mut result = journal.read_value("result.json").unwrap();
    result.as_object_mut().unwrap().remove("releaseReceipt");
    journal.write_value("result.json", &result).unwrap();
    assert!(fixture
        .target("HEAD")
        .require_receipt(&fixture.home, id)
        .is_err());
    assert!(fixture.cli(&["verify", "HEAD", "--release"])["error"]
        .as_str()
        .unwrap()
        .contains("no valid passing release receipt"));

    fixture.policy(json!({ "run": "ci" }));
    fixture.git(&["commit", "-qm", "Require CI evidence"]);
    fixture.trust_head();
    assert_eq!(fixture.cli(&["verify", "HEAD"])["code"], 0);
    let waiting = fixture.cli(&["verify", "HEAD", "--release"]);
    assert_eq!(waiting["code"], 2, "{waiting}");
    assert_eq!(waiting["result"]["verdict"], "waiting-ci");
    assert_eq!(waiting["result"]["releasePlan"]["version"], 1);
    assert_eq!(waiting["result"]["commands"], json!([]));
    assert!(waiting["result"].get("releaseReceipt").is_none());
    let id = run_id(&waiting);
    let events = fixture.events(id);
    assert_eq!(fixture.cli(&["verify", "--resume", id]), waiting);
    assert_eq!(fixture.events(id), events);
    assert!(fixture
        .target("HEAD")
        .require_receipt(&fixture.home, id)
        .is_err());
}

#[test]
fn configured_ci_requires_pinned_identities_and_all_three_platforms() {
    let release = json!({ "run": "ci", "github": {
        "repository": "example/project", "repositoryId": 5, "workflowId": 7,
        "workflowPath": ".github/workflows/release.yml", "branch": "main",
        "checks": [
            { "name": "test Windows", "os": "windows", "runnerLabel": "windows-latest", "steps": ["Full test suite"] },
            { "name": "test Linux", "os": "linux", "runnerLabel": "ubuntu-latest", "steps": ["Full test suite"] },
            { "name": "test macOS", "os": "macos", "runnerLabel": "macos-latest", "steps": ["Full test suite"] }
        ]
    } });
    let fixture = Fixture::new(release.clone());
    let pinned = fixture.target("HEAD");
    let no_override = fixture.cli(&["verify", "HEAD", "--release", "--args", "not-read.json"]);
    assert!(no_override["error"]
        .as_str()
        .unwrap()
        .contains("committed release policy"));
    assert!(pinned
        .require_receipt(&fixture.home, "caller-json")
        .is_err());
    for (path, replacement, expected) in [
        ("/github/repositoryId", json!(0), "repositoryId"),
        ("/github/workflowId", json!(null), "workflowId"),
        ("/github/checks/2/os", json!("linux"), "runnerLabel"),
        (
            "/github/checks/2/steps",
            json!([]),
            "required workflow step",
        ),
        (
            "/github/checks/2/name",
            json!("test Windows"),
            "unique job name",
        ),
        (
            "/github/checks/2",
            release["github"]["checks"][1].clone(),
            "unique job name",
        ),
    ] {
        let mut invalid = release.clone();
        *invalid.pointer_mut(path).unwrap() = replacement;
        fixture.policy(invalid);
        fixture.git(&["commit", "-qm", "Invalid CI release policy"]);
        fixture.trust_head();
        let refused = fixture.cli(&["verify", "HEAD", "--release"]);
        assert!(
            refused["error"].as_str().unwrap().contains(expected),
            "{refused}"
        );
    }
    let mut invalid = release;
    invalid["github"]["checks"].as_array_mut().unwrap().pop();
    fixture.policy(invalid);
    fixture.git(&["commit", "-qm", "Missing macOS coverage"]);
    fixture.trust_head();
    let refused = fixture.cli(&["verify", "HEAD", "--release"]);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("Windows, Linux and macOS"),
        "{refused}"
    );
}

#[test]
fn interruption_recovers_known_effects_and_stops_on_unknown_effects() {
    for lose_outcome in [false, true] {
        let fixture = Fixture::new(json!({ "run": "local", "commands": [FIRST, SECOND] }));
        let cut = fixture.child(&["verify", "HEAD", "--release"], Some(CUT_AFTER_FIRST));
        assert_eq!(
            cut.status.code(),
            Some(zodchi_flow::CUT_EXIT),
            "{}",
            String::from_utf8_lossy(&cut.stderr)
        );
        let run_dir = fs::read_dir(journal::flows_dir(&fixture.home))
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.path().join("run.json").is_file())
            .unwrap();
        let id = run_dir.file_name().into_string().unwrap();
        assert!(fixture
            .target("HEAD")
            .require_receipt(&fixture.home, &id)
            .is_err());
        if lose_outcome {
            // Model a cut after the command's effect and before its result reached the journal.
            let mut events = fixture.events(&id);
            assert_eq!(events.pop().unwrap()["kind"], "check ended");
            let jsonl: String = events.iter().map(|e| format!("{e}\n")).collect();
            fs::write(run_dir.path().join("events.jsonl"), jsonl).unwrap();
        }
        let resumed = fixture.cli(&["verify", "HEAD", "--release"]);
        assert_eq!(run_id(&resumed), id);
        let starts = fixture
            .events(&id)
            .iter()
            .filter(|e| e["kind"] == "check started")
            .count();
        if lose_outcome {
            assert_eq!(resumed["code"], 2, "{resumed}");
            assert_eq!(resumed["result"]["verdict"], "stopped");
            assert_eq!(starts, 1);
            let target = fixture.target("HEAD");
            assert!(target.require_receipt(&fixture.home, &id).is_err());
            let retried = fixture.cli(&["verify", "--resume", &id, "--rerun", "verify"]);
            assert_eq!(retried["code"], 0, "{retried}");
            target.require_receipt(&fixture.home, &id).unwrap();
        } else {
            assert_eq!(resumed["code"], 0, "{resumed}");
            assert_eq!(starts, 2);
            fixture
                .target("HEAD")
                .require_receipt(&fixture.home, &id)
                .unwrap();
        }
    }
}
