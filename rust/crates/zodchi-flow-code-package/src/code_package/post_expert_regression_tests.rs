use super::{record_post_expert_answer, resume_post_expert, Point, Workspace};
use crate::candidate;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::util::{sha256_hex, GatewayError, Result};
use zodchi_flow_engine::{
    boundary::Exit,
    checks, claims,
    git::Git,
    journal::{new_run_id, Journal},
};

const LABEL: &str = "post-expert";
const CODE: &str = "code.bin";
const GONE: &str = "gone.bin";
const BASE_BYTES: &[u8] = b"original\n";
const LATE_BYTES: &[u8] = b"\xfflater\r\n\0";
const SNAPSHOT: &str = "post-expert.json";

struct Fixture {
    root: PathBuf,
    project: Git,
    stage: Git,
    claim_dir: PathBuf,
    journal: Journal,
    run: Value,
    id: String,
    base: String,
    candidate: Value,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("post-expert-{}", new_run_id()));
        fs::create_dir(&root).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let project = Git::new(&repo);
        project.run(&["init", "-q", "-b", "main"]).unwrap();
        for (key, value) in [
            ("user.name", "Fixture"),
            ("user.email", "fixture@localhost"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            project.run(&["config", "--local", key, value]).unwrap();
        }
        fs::write(repo.join(CODE), BASE_BYTES).unwrap();
        fs::write(repo.join("fix.md"), "Correct the reviewed behavior.\n").unwrap();
        project.run(&["add", "."]).unwrap();
        project.run(&["commit", "-qm", "Fixture base"]).unwrap();
        let base = project.rev("HEAD").unwrap();

        let id = new_run_id();
        let run = json!({
            "workflow": "code-package",
            "version": "1",
            "base": base,
            "repo": repo,
            "branch": "refs/heads/main",
            "inputs": {
                "args": {
                    "label": LABEL,
                    "repo": repo,
                    "brief": "fix.md",
                    "files": [CODE, GONE],
                    "mode": "expert",
                    "isolated": true,
                    "rounds": 1,
                    "checks": [],
                    "verify": [],
                },
            },
        });
        let home = root.join("home");
        let mut journal = Journal::create(&home, &id, &run).unwrap();
        let stage = Git::new(&root.join("stage"));
        candidate::prepare(&project, &stage, &base).unwrap();
        stage
            .run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        fs::write(stage.root.join(CODE), b"reviewed\n").unwrap();
        stage.run(&["add", "--", CODE]).unwrap();
        stage
            .run(&["update-index", "--chmod=-x", "--", CODE])
            .unwrap();
        let tree = stage.run(&["write-tree"]).unwrap();
        let candidate =
            candidate::pin(&project, &stage, &id, 2, &base, tree.trim(), LABEL).unwrap();
        let commit = candidate["commit"].as_str().unwrap();
        stage.run(&["reset", "--hard", commit]).unwrap();

        let claim_dir = claims::claims_dir(&claims::norm(repo.to_str().unwrap()).unwrap());
        let paths = [String::from(CODE), String::from(GONE)];
        assert!(
            claims::open(&claim_dir, LABEL, &id, &paths, "fix.md", &base)
                .unwrap()
                .is_empty()
        );

        let review = json!({
            "kind": "done", "step": "review 2", "attempt": 1,
            "result": {"verdict": "changes_requested", "summary": "Still open", "findings": []},
        });
        journal.append(review).unwrap();
        let review = journal.events().last().unwrap();
        let waiting = json!({
            "kind": "waiting",
            "step": "review 2",
            "reason": "review round limit",
            "round": 2,
            "expertUsed": true,
            "question": "The expert round did not resolve the review.",
            "postExpert": {
                "version": 1,
                "mode": "isolated",
                "writerMode": "expert",
                "base": base,
                "branch": "refs/heads/main",
                "candidate": candidate,
                "reviewSeq": review["seq"],
                "reviewDigest": sha256_hex(review.to_string()),
                "paths": paths,
                "workspaces": [{"name": "stage", "root": stage.root, "head": commit}],
            },
        });
        journal.append(waiting).unwrap();

        fs::write(stage.root.join(CODE), LATE_BYTES).unwrap();

        Self {
            root,
            project,
            stage,
            claim_dir,
            journal,
            run,
            id,
            base,
            candidate,
        }
    }

    fn answer(&mut self, text: &str) -> Result<Exit> {
        let _lock = self.journal.lock()?;
        self.journal.load()?;
        record_post_expert_answer(&mut self.journal, &self.run, &self.id, text, 500, 2_000)
    }

    fn resume(&mut self, point: impl FnMut(Point) -> Result<()>) -> Result<Option<Exit>> {
        let _lock = self.journal.lock()?;
        self.journal.load()?;
        let workspaces = [Workspace {
            name: "stage",
            git: &self.stage,
        }];
        resume_post_expert(
            &mut self.journal,
            &self.run,
            &self.id,
            &self.project,
            &workspaces,
            |_| Ok(()),
            point,
        )
    }

    fn held(&self) -> bool {
        claims::holds(
            &self.claim_dir,
            LABEL,
            &self.id,
            &[String::from(CODE), String::from(GONE)],
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn unstaged_new_claimed_file_is_preserved() {
    let mut fixture = Fixture::new();
    assert!(fixture
        .stage
        .entry_at(fixture.candidate["commit"].as_str().unwrap(), GONE)
        .unwrap()
        .is_none());
    assert!(fixture.stage.index_mode(GONE).unwrap().is_none());
    fs::write(fixture.stage.root.join(GONE), LATE_BYTES).unwrap();
    fixture.answer("preserve").unwrap();
    let result = fixture.resume(|_| Ok(())).unwrap().unwrap();
    assert_eq!(result.result["status"], "closed");
    let snapshot = fixture.journal.read_value(SNAPSHOT).unwrap();
    assert_eq!(
        snapshot["workspaces"]["stage"]["files"][GONE],
        json!({"bytes": LATE_BYTES, "mode": "100644"})
    );
}

#[test]
fn label_reuse_keeps_interrupted_and_finished_corrections_available() {
    let mut fixture = Fixture::new();
    fixture
        .answer("correct\nlabel: next-fix\nbrief: fix.md\npath: code.bin\n")
        .unwrap();
    fixture
        .resume(|point| {
            if matches!(point, Point::ClaimReleased) {
                return Err(GatewayError("cut after release".into()));
            }
            Ok(())
        })
        .err()
        .expect("release cut");
    let next_id = new_run_id();
    let paths = [String::from(CODE), String::from(GONE)];
    assert!(claims::open(
        &fixture.claim_dir,
        LABEL,
        &next_id,
        &paths,
        "fix.md",
        &fixture.base
    )
    .unwrap()
    .is_empty());
    let result = fixture
        .resume(|_| panic!("released run must not recapture"))
        .unwrap()
        .unwrap()
        .result;
    assert_eq!(result["correction"]["draft"]["label"], "next-fix");
    assert_eq!(
        fixture
            .resume(|_| panic!("finished replay must not recapture"))
            .unwrap()
            .unwrap()
            .result,
        result
    );
    assert!(claims::holds(&fixture.claim_dir, LABEL, &next_id, &paths));
    assert!(claims::close(&fixture.claim_dir, LABEL, &next_id, "closed").unwrap());
}

#[test]
fn finished_legacy_run_replays_after_label_reuse() {
    let mut fixture = Fixture::new();
    fixture.answer("preserve").unwrap();
    let result = fixture.resume(|_| Ok(())).unwrap().unwrap().result;
    fs::remove_file(fixture.journal.file("post-expert-release.json")).unwrap();
    let next_id = new_run_id();
    let paths = [String::from(CODE), String::from(GONE)];
    assert!(claims::open(
        &fixture.claim_dir,
        LABEL,
        &next_id,
        &paths,
        "fix.md",
        &fixture.base
    )
    .unwrap()
    .is_empty());
    assert_eq!(
        fixture
            .resume(|_| panic!("finished replay must not recapture"))
            .unwrap()
            .unwrap()
            .result,
        result
    );
    assert!(claims::holds(&fixture.claim_dir, LABEL, &next_id, &paths));
    assert!(claims::close(&fixture.claim_dir, LABEL, &next_id, "closed").unwrap());
}

#[test]
fn correction_label_is_validated_before_recording_answer() {
    let mut fixture = Fixture::new();
    let before = fixture.journal.snapshot().unwrap();
    let long_label = "a".repeat(61);
    let reply = format!(
        "correct\nlabel: {}\nbrief: fix.md\npath: code.bin\n",
        long_label
    );
    assert!(fixture.answer(&reply).is_err());
    assert_eq!(fixture.journal.snapshot().unwrap(), before);
    assert!(fixture.held());
    fixture
        .answer("correct\nlabel: valid-fix\nbrief: fix.md\npath: code.bin\n")
        .unwrap();
    assert_eq!(
        fixture.resume(|_| Ok(())).unwrap().unwrap().result["correction"]["draft"]["label"],
        "valid-fix"
    );
}
