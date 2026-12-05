//! Replay completed writer receipts with no gateway or model calls.

use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};
use zodchi_flow_code_package::{resume, Exit};
use zodchi_flow_engine::{
    agent, args, checks, claims,
    git::Git,
    journal::{new_run_id, Journal},
};

const CHILD: &str = "ZODCHI_SAVED_WRITE_FIXTURE";
const CODE: &str = "code.txt";
const EXTRA: &str = "extra.txt";
const PROTECTED: &str = "tests/check.txt";
const BASE: &[u8] = b"original\n";
const CHANGE: &[u8] = b"proposed\n";

fn cli(args: &[&str]) -> Exit {
    zodchi_flow::cli(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).unwrap()
}

struct Fixture {
    git: Git,
    journal: Journal,
    id: String,
    base: String,
    claims: std::path::PathBuf,
}

impl Fixture {
    fn new(root: &Path, home: &Path, files: &[&str], path: &str, agent_mode: bool) -> Self {
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("tests")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        git.run(&["config", "core.autocrlf", "false"]).unwrap();
        fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        for name in [CODE, EXTRA, PROTECTED] {
            fs::write(repo.join(name), BASE).unwrap();
        }
        git.run(&["add", "."]).unwrap();
        git.run(&["commit", "-qm", "Fixture base"]).unwrap();
        let base = git.rev("HEAD").unwrap();
        let id = new_run_id();
        let raw = json!({
            "label": "saved-write", "repo": repo, "brief": "fixture.md",
            "files": files, "mode": if agent_mode { "agent" } else { "expert" },
            "rounds": 1, "checks": [], "verify": [],
        });
        let claims = claims::claims_dir(&args::parse(&raw).unwrap().repo_norm);
        let mut journal = Journal::create(
            home,
            &id,
            &json!({
                "workflow": "code-package", "version": "1", "base": base,
                "repo": repo, "branch": "refs/heads/main", "inputs": { "args": raw },
            }),
        )
        .unwrap();
        journal
            .write_text("brief.md", "Apply the proposed edit.")
            .unwrap();
        let result = if agent_mode {
            let workspace = home.join("flow-writers").join(&id).join("write");
            let claimed: Vec<_> = files.iter().map(|path| path.to_string()).collect();
            let snapshot =
                agent::prepare(&git, &workspace, &base, &claimed, &[], &journal.file("tmp"))
                    .unwrap();
            journal.append(json!({
                "kind": "writer prepared", "step": "write", "attempt": 1, "round": 0, "snapshot": snapshot,
            })).unwrap();
            fs::write(workspace.join(path), CHANGE).unwrap();
            json!({ "status": "done", "summary": "Edited the fixture", "questions": [] })
        } else {
            let baseline = git.blob_of_file(path).unwrap();
            json!({
                "status": "done", "summary": "Edited the fixture", "questions": [],
                "changes": [{ "op": "modify", "path": path, "baseBlob": baseline, "content": "proposed\n" }],
            })
        };
        for (step, result) in [
            ("write", result),
            (
                "review 1",
                json!({ "verdict": "approved", "summary": "Approved", "findings": [] }),
            ),
        ] {
            journal
                .append(json!({ "kind": "done", "step": step, "attempt": 1, "result": result }))
                .unwrap();
        }
        Self {
            git,
            journal,
            id,
            base,
            claims,
        }
    }

    fn resume(&self) -> Exit {
        let exit = resume(&self.id, None, None).unwrap();
        let events = self.journal.snapshot().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event["kind"] == "done" && event["step"] == "write")
                .count(),
            1
        );
        assert!(
            !events.iter().any(|event| event["effect"] == "gateway job"),
            "{events:?}"
        );
        exit
    }

    fn refused(&self, reason: &str, path: &str) -> Value {
        let index = fs::read(self.git.root.join(".git/index")).unwrap();
        let bytes = fs::read(self.git.root.join(path)).unwrap();
        let exit = self.resume();
        assert_eq!(exit.code, 2, "{}", exit.result);
        assert_eq!(exit.result["status"], "waiting");
        assert_eq!(exit.result["savedWrite"]["paths"], json!([path]));
        let status = cli(&["status", &self.id]).result;
        assert_eq!(status["reason"], reason);
        for key in ["savedWrite", "next", "owningRuns", "conflicts"] {
            assert_eq!(status[key], exit.result[key], "{key}");
        }
        let events = self.journal.snapshot().unwrap();
        let receipt = &exit.result["savedWrite"];
        assert!(events
            .iter()
            .any(|event| event["seq"] == receipt["resultSeq"]
                && event["kind"] == "done"
                && event["step"] == receipt["step"]));
        assert!(!events.iter().any(|event| event["effect"] == "apply patch"));
        assert_eq!(self.git.rev("HEAD").unwrap(), self.base);
        assert_eq!(fs::read(self.git.root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(self.git.root.join(path)).unwrap(), bytes);
        status
    }

    fn accept(&self, path: &str) {
        let file = self.journal.file("scope.json");
        fs::write(&file, json!([path]).to_string()).unwrap();
        let exit = cli(&["reply", &self.id, "--allow-files", file.to_str().unwrap()]);
        assert_eq!(exit.code, 0, "{}", exit.result);
    }

    fn applied(&self, path: &str, saved: &Value) {
        let exit = self.resume();
        assert_eq!(exit.code, 0, "{}", exit.result);
        assert_eq!(exit.result["savedWrite"], *saved);
        assert_eq!(fs::read(self.git.root.join(path)).unwrap(), CHANGE);
        assert_ne!(self.git.rev("HEAD").unwrap(), self.base);
    }
}

#[test]
fn saved_write_is_inspectable_and_replayed_after_refusal() {
    let Some(root) = std::env::var_os(CHILD).map(std::path::PathBuf::from) else {
        let root = zodchi_flow_engine::checks::temp_dir("test", "saved-write").unwrap();
        fs::create_dir_all(root.join("home")).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "saved_write_recovery::saved_write_is_inspectable_and_replayed_after_refusal",
                "--nocapture",
            ])
            .env(CHILD, &root)
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("ZODCHI_HOME", root.join("zodchi"))
            .env("CODEX_HOME", root.join("codex"))
            .env_remove("ZODCHI_FLOW_CUT")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("empty-git-config"))
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .output()
            .unwrap();
        checks::remove(&root);
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    };

    let home = root.join("zodchi");
    for case in ["outside", "protected", "stale"] {
        let workspace = root.join(case);
        match case {
            "outside" => {
                let f = Fixture::new(&workspace, &home, &[CODE], EXTRA, true);
                let owner = new_run_id();
                assert!(claims::open(
                    &f.claims,
                    "owner",
                    &owner,
                    &[EXTRA.into()],
                    "other.md",
                    &f.base
                )
                .unwrap()
                .is_empty());
                let held = f.refused("claim conflict", EXTRA);
                assert_eq!(held["owningRuns"], json!([owner]));
                assert!(held["next"]
                    .as_str()
                    .unwrap()
                    .contains("Wait for the other package"));
                assert!(claims::close(&f.claims, "owner", &owner, "closed").unwrap());
                let legacy = claims::file(&f.claims, "legacy");
                fs::write(
                    &legacy,
                    json!({"label": "legacy", "status": "open", "files": [EXTRA]}).to_string(),
                )
                .unwrap();
                assert!(f
                    .refused("claim conflict", EXTRA)
                    .get("owningRuns")
                    .is_none());
                fs::remove_file(legacy).unwrap();
                let waiting = f.refused("scope", EXTRA);
                assert_eq!(waiting["savedWrite"], held["savedWrite"]);
                assert!(waiting.get("owningRuns").is_none());
                assert!(waiting["next"]
                    .as_str()
                    .unwrap()
                    .contains("exactly the proposed paths"));
                assert_eq!(
                    f.refused("scope", EXTRA)["savedWrite"],
                    waiting["savedWrite"]
                );
                f.accept(EXTRA);
                f.applied(EXTRA, &held["savedWrite"]);
            }
            "protected" => {
                let f = Fixture::new(&workspace, &home, &[PROTECTED], PROTECTED, true);
                let waiting = f.refused("protected change", PROTECTED);
                assert_eq!(waiting["protectedChanged"], json!([PROTECTED]));
                assert_eq!(
                    waiting["savedWrite"]["baselineBlobs"][PROTECTED],
                    json!(f.git.blob_of(BASE).unwrap())
                );
                f.accept(PROTECTED);
                f.applied(PROTECTED, &waiting["savedWrite"]);
            }
            _ => {
                let f = Fixture::new(&workspace, &home, &[CODE], CODE, false);
                fs::write(f.git.root.join(CODE), "local work\n").unwrap();
                let waiting = f.refused("stale patch", CODE);
                assert!(waiting.get("owningRuns").is_none());
                assert!(waiting["next"]
                    .as_str()
                    .unwrap()
                    .contains("To change the patch"));
                fs::write(f.git.root.join(CODE), BASE).unwrap();
                f.applied(CODE, &waiting["savedWrite"]);
            }
        }
    }
}
