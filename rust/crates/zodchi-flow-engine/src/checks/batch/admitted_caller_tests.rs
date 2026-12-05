use super::super::command_log;
use crate::checks::{self, CheckOutcome, ProjectPaths};
use crate::git::Git;
use crate::journal::Journal;
use crate::verify::{self, release, Plan};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

const STEP: &str = "verify";
const RELEASE_SOURCE: &str = "project.levels.release";
const WORKSPACE_ID: &str = "0123456789abcdef0123456789abcdef";
const RELEASE_COMMAND: &str = r#"printf '%s' "$CHECK_OUTPUT" > observed"#;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        checks::remove(&self.0);
    }
}

struct Fixture {
    scratch: Scratch,
    home: PathBuf,
    dirs: [PathBuf; 1],
    git: Git,
    paths: ProjectPaths,
    commit: String,
    tree: String,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch(checks::temp_dir("admitted-callers", "verify").unwrap());
        let home = scratch.0.join("home");
        let repo = scratch.0.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "fixture",
        ])
        .unwrap();
        let commit = git.rev("HEAD").unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let paths = ProjectPaths::new(&home, &git).unwrap();
        Self {
            dirs: [scratch.0.join("selected")],
            scratch,
            home,
            git,
            paths,
            commit,
            tree,
        }
    }

    fn shared_paths(&self) -> [PathBuf; 2] {
        let slug = self.paths.cache.file_name().unwrap();
        [self.paths.check_root().join(slug), self.paths.cache.clone()]
    }

    fn intent(&self, journal: &mut Journal, attempt: u32) {
        journal
            .append(json!({
                "kind": "intent",
                "step": STEP,
                "round": 1,
                "attempt": attempt,
                "effect": "run checks",
                "tree": self.tree,
                "head": self.commit,
                "workspaceId": WORKSPACE_ID,
            }))
            .unwrap();
    }

    fn complete(
        &self,
        journal: &mut Journal,
        attempt: u32,
        logs: &Path,
        commands: &[(&str, &str)],
    ) -> Vec<Value> {
        commands
            .iter()
            .enumerate()
            .map(|(i, &(source, command))| {
                let mut event = json!({
                    "kind": "check started",
                    "step": STEP,
                    "attempt": attempt,
                    "tree": self.tree,
                    "commandIndex": i + 1,
                    "pid": 42,
                });
                journal.append(event.clone()).unwrap();
                let row = json!({
                    "command": command,
                    "source": source,
                    "exitCode": 0,
                    "log": command_log(logs, source, 1).display().to_string(),
                    "ms": 0,
                    "note": "",
                });
                event["kind"] = json!("check ended");
                event["result"] = row.clone();
                journal.append(event).unwrap();
                row
            })
            .collect()
    }
}

#[test]
fn standalone_terminal_replay_of_all_groups_still_requires_shared_admission() {
    let f = Fixture::new();
    let mut journal = Journal::create(&f.home, "standalone", &json!({})).unwrap();
    let attempt = journal.attempt(STEP);
    let logs = journal.file(&format!("logs/verify-{attempt}"));
    let plan = Plan::from_pin(
        &json!({
            "setup": [": setup"],
            "setupSource": "args.setup",
            "checks": [": fast"],
            "checkSource": "project.checks",
            "verify": [": verify"],
            "verifySource": "project.verify",
            "fullLocal": [": full"],
            "fullInCi": false,
            "checkEnvTemplate": {},
        }),
        None,
    )
    .unwrap();
    f.intent(&mut journal, attempt);
    let expected = f.complete(
        &mut journal,
        attempt,
        &logs,
        &[
            ("setup", ": setup"),
            ("checks", ": fast"),
            ("verify", ": verify"),
            ("project.full", ": full"),
        ],
    );
    let batch = verify::check_batch(&f.git, &f.commit, &f.tree, &logs, &plan, attempt);
    assert_eq!(batch.environment.extra, Some(&plan.project().env));

    let run = |journal: &mut Journal, setting| {
        batch.run_admitted_in(
            &f.home,
            journal,
            &f.paths,
            &plan.project().cache,
            Some(&plan),
            (&plan.setup, &plan.full_local),
            &[],
            (&f.dirs, false, Some(std::ffi::OsStr::new(setting)), false),
            |_| panic!("terminal evidence must not export"),
        )
    };
    assert!(run(&mut journal, "invalid").is_err());
    assert!(journal.last("check slot acquired", STEP, attempt).is_none());

    let (outcome, used) = run(&mut journal, "1").unwrap();
    let CheckOutcome::Finished { checkout, evidence } = outcome else {
        panic!("terminal standalone evidence must replay after admission");
    };
    let paths = f.shared_paths();
    assert_eq!(checkout, paths[0].join("checkout"));
    assert_eq!(used, Some(paths));
    assert_eq!(evidence, expected);
    assert_eq!(journal.all("check slot acquired", STEP, attempt).len(), 1);
    assert_eq!(journal.all("check started", STEP, attempt).len(), 4);
    assert_eq!(journal.all("check ended", STEP, attempt).len(), 4);
    assert!(!checkout.exists());
    assert!(!logs.exists());
    assert!(!f.dirs[0].join("check-slot.json").exists());
}

#[test]
fn local_release_reexports_an_intent_with_no_result_using_the_legacy_environment() {
    let f = Fixture::new();
    let mut journal = Journal::create(&f.home, "release", &json!({})).unwrap();
    let attempt = journal.attempt(STEP);
    let logs = journal.file(&format!("logs/release-{attempt}"));
    let commands = [String::from(RELEASE_COMMAND)];
    let plan = release::local_check_plan(
        &f.git,
        &f.commit,
        &f.paths,
        &json!({ "env": { "CHECK_OUTPUT": "{cache}" }, "cache": ["target"] }),
        &commands,
    )
    .unwrap();
    let legacy_cache = f.paths.cache.to_string_lossy();
    assert_eq!(
        plan.to_json()["checkEnvTemplate"]["CHECK_OUTPUT"],
        "{cache}"
    );
    assert_eq!(
        plan.project().env["CHECK_OUTPUT"].as_str(),
        legacy_cache.as_ref()
    );

    f.intent(&mut journal, attempt);
    let batch = release::local_check_batch(&f.git, &f.commit, &f.tree, &logs, &plan, attempt);
    assert_eq!(batch.environment.extra, Some(&plan.project().env));
    let (outcome, used) = batch
        .run_admitted_in(
            &f.home,
            &mut journal,
            &f.paths,
            &plan.project().cache,
            Some(&plan),
            (&[], &[]),
            &[],
            (&f.dirs, false, Some(std::ffi::OsStr::new("1")), false),
            |staging| {
                assert!(staging.starts_with(&f.scratch.0));
                let snapshot = f.git.init_snapshot(staging)?;
                snapshot.run(&[
                    "reset",
                    "--hard",
                    "--quiet",
                    "--no-recurse-submodules",
                    &f.commit,
                ])?;
                Ok(())
            },
        )
        .unwrap();

    let CheckOutcome::Finished { checkout, evidence } = outcome else {
        panic!("a release intent with no completed command must re-export");
    };
    let paths = f.shared_paths();
    assert_eq!(checkout, paths[0].join("checkout"));
    assert_eq!(used, Some(paths));
    assert_eq!(evidence.len(), 1);
    assert!(checks::passed(&evidence), "{evidence:?}");
    assert_eq!(evidence[0]["command"], RELEASE_COMMAND);
    assert_eq!(evidence[0]["source"], RELEASE_SOURCE);
    assert_eq!(
        evidence[0]["log"],
        command_log(&logs, RELEASE_SOURCE, 1).display().to_string()
    );
    assert_eq!(
        fs::read_to_string(checkout.join("observed")).unwrap(),
        legacy_cache.as_ref()
    );
    assert!(f.paths.cache.is_dir());
    let marker: Value = serde_json::from_slice(
        &fs::read(checkout.join(".git").join("zodchi-check-workspace.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker, json!({ "id": WORKSPACE_ID, "tree": f.tree }));
    assert_eq!(journal.all("intent", STEP, attempt).len(), 1);
    assert_eq!(journal.all("check started", STEP, attempt).len(), 1);
    assert_eq!(journal.all("check ended", STEP, attempt).len(), 1);
    let acquired = journal.last("check slot acquired", STEP, attempt).unwrap();
    let started = journal.last("check started", STEP, attempt).unwrap();
    assert!(acquired["seq"].as_u64().unwrap() < started["seq"].as_u64().unwrap());
}
