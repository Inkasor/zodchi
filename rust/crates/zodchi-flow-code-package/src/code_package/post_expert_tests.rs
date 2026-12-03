use super::{record_post_expert_answer, resume_post_expert, Point, Workspace};
use crate::candidate;
use crate::code_package::owner_io::answer_form;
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
    waiting: Value,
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
        fs::write(repo.join(GONE), BASE_BYTES).unwrap();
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
        let waiting = journal.events().last().unwrap().clone();

        fs::write(stage.root.join(CODE), LATE_BYTES).unwrap();
        fs::remove_file(stage.root.join(GONE)).unwrap();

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
            waiting,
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

    fn count(&self, kind: &str) -> usize {
        self.journal
            .snapshot()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == kind)
            .count()
    }

    fn assert_refused(&mut self, reason: &str) {
        let error = self.resume(|_| Ok(())).err().expect("preservation refused");
        assert_eq!(error.0, reason);
        assert!(self.held());
        assert!(!self.journal.file(SNAPSHOT).try_exists().unwrap());
        assert_eq!(self.count("post-expert snapshot"), 0);
        assert_eq!(self.count("closed"), 0);
        assert_eq!(self.count("finished"), 0);
        assert!(self.journal.read_value("result.json").is_none());
        assert_eq!(self.project.rev("HEAD").unwrap(), self.base);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn budget(operation: &str, actual: &mut usize) {
    const ROWS: usize = 2;
    const BUDGET: usize = 2 * ROWS;
    *actual += 1;
    assert!(
        *actual <= BUDGET,
        "operation={operation} rows={ROWS} actual={actual} budget={BUDGET}"
    );
}

#[test]
fn choices_belong_to_the_bound_post_expert_review_wait() {
    let fixture = Fixture::new();
    let offered = |run: &Value, waiting: &Value, option: &str| {
        answer_form(&fixture.id, run, waiting, 500, 2_000).is_some_and(|form| {
            form["options"]
                .as_array()
                .is_some_and(|options| options.iter().any(|value| value == option))
        })
    };
    for option in ["preserve", "correct"] {
        assert!(offered(&fixture.run, &fixture.waiting, option));

        let mut earlier = fixture.waiting.clone();
        earlier["expertUsed"] = json!(false);
        assert!(!offered(&fixture.run, &earlier, option));

        let mut checks = fixture.waiting.clone();
        checks["reason"] = json!("check fix limit");
        assert!(!offered(&fixture.run, &checks, option));

        let mut direct = fixture.run.clone();
        direct["inputs"]["args"]["isolated"] = json!(false);
        assert!(!offered(&direct, &fixture.waiting, option));

        let mut legacy = fixture.waiting.clone();
        legacy.as_object_mut().unwrap().remove("postExpert");
        assert!(!offered(&fixture.run, &legacy, option));
    }
}

#[test]
fn reviewed_candidate_and_later_bytes_survive_both_cuts() {
    let mut fixture = Fixture::new();
    let index = fixture.project.root.join(".git").join("index");
    let original_index = fs::read(&index).unwrap();
    let reply = fixture.answer("preserve").unwrap();
    assert_eq!(reply.result["status"], "ready");
    assert_ne!(reply.result["approved"], true);
    assert!(fixture.held());
    assert!(!fixture.journal.file(SNAPSHOT).try_exists().unwrap());

    let mut probes = 0;
    let mut reads = 0;
    let error = fixture
        .resume(|point| {
            match point {
                Point::ProbePath => budget("workspace path probe", &mut probes),
                Point::ReadPath => budget("workspace file read", &mut reads),
                Point::SnapshotDurable => return Err(GatewayError("cut after snapshot".into())),
                Point::ClaimReleased => panic!("claim released before snapshot cut"),
            }
            Ok(())
        })
        .err()
        .expect("snapshot cut");
    assert_eq!(error.0, "cut after snapshot");
    assert!(probes >= 2);
    assert!(reads >= 1);
    assert!(fixture.held());
    assert_eq!(fixture.count("post-expert snapshot"), 1);
    assert_eq!(fixture.count("post-expert release intent"), 0);
    assert_eq!(fixture.count("closed"), 0);

    let snapshot = fixture.journal.read_value(SNAPSHOT).unwrap();
    assert_eq!(snapshot["candidate"], fixture.candidate);
    assert_eq!(
        snapshot["workspaces"]["stage"]["files"][CODE],
        json!({"bytes": LATE_BYTES, "mode": "100644"})
    );
    let files = snapshot["workspaces"]["stage"]["files"]
        .as_object()
        .unwrap();
    assert_eq!(files.get(GONE), Some(&Value::Null));
    let proof = fixture
        .journal
        .snapshot()
        .unwrap()
        .into_iter()
        .find(|row| row["kind"] == "post-expert snapshot")
        .unwrap();
    assert_eq!(proof["digest"], sha256_hex(snapshot.to_string()));
    let reference = fixture.candidate["ref"].as_str().unwrap();
    let commit = fixture.project.rev(reference).unwrap();
    assert_eq!(fixture.candidate["commit"], commit);
    assert_eq!(
        fixture
            .project
            .run(&["show", &format!("{commit}:{CODE}")])
            .unwrap()
            .trim_end(),
        "reviewed"
    );

    let error = fixture
        .resume(|point| {
            if matches!(point, Point::ClaimReleased) {
                return Err(GatewayError("cut after claim release".into()));
            }
            Ok(())
        })
        .err()
        .expect("release cut");
    assert_eq!(error.0, "cut after claim release");
    assert!(!fixture.held());
    assert_eq!(fixture.count("post-expert release intent"), 1);
    assert_eq!(fixture.count("finished"), 0);
    assert_eq!(fs::read(fixture.stage.root.join(CODE)).unwrap(), LATE_BYTES);
    checks::remove(&fixture.stage.root);

    let exit = fixture
        .resume(|_| panic!("released preservation must not repeat workspace effects"))
        .unwrap()
        .unwrap();
    assert_eq!(exit.code, 2);
    assert_eq!(exit.result["status"], "closed");
    assert_eq!(exit.result["approved"], false);
    assert_eq!(exit.result["candidate"], fixture.candidate);
    assert_eq!(exit.result["preservation"]["digest"], proof["digest"]);
    assert!(exit.result.get("correction").is_none());
    assert_eq!(fixture.journal.read_value(SNAPSHOT), Some(snapshot));
    assert_eq!(
        fixture
            .resume(|_| panic!("finished replay has no effects"))
            .unwrap()
            .unwrap()
            .result,
        exit.result
    );
    for kind in [
        "post-expert snapshot",
        "post-expert release intent",
        "closed",
        "finished",
    ] {
        assert_eq!(fixture.count(kind), 1, "{kind}");
    }
    assert_eq!(fixture.project.rev("HEAD").unwrap(), fixture.base);
    assert_eq!(fs::read(index).unwrap(), original_index);
    assert_eq!(
        fs::read(fixture.project.root.join(CODE)).unwrap(),
        BASE_BYTES
    );
}

#[test]
fn moved_candidate_ref_is_not_a_preservation_receipt() {
    let mut fixture = Fixture::new();
    fixture.answer("preserve").unwrap();
    let reference = fixture.candidate["ref"].as_str().unwrap();
    fixture
        .project
        .run(&["update-ref", reference, &fixture.base])
        .unwrap();
    fixture.assert_refused("Post-expert candidate receipt does not match.");
}

#[test]
fn moved_workspace_head_is_not_the_bound_baseline() {
    let mut fixture = Fixture::new();
    fixture.answer("preserve").unwrap();
    fixture
        .stage
        .run(&["reset", "--soft", &fixture.base])
        .unwrap();
    fixture.assert_refused("Post-expert workspace baseline does not match.");
}

#[test]
fn a_directory_cannot_stand_in_for_an_owned_file() {
    let mut fixture = Fixture::new();
    fixture.answer("preserve").unwrap();
    let file = fixture.stage.root.join(CODE);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    fixture.assert_refused("Post-expert workspace path is not a regular file.");
}

#[test]
fn changed_run_mode_does_not_authorize_preservation() {
    let mut fixture = Fixture::new();
    fixture.answer("preserve").unwrap();
    fixture.run["inputs"]["args"]["isolated"] = json!(false);
    fixture.assert_refused("Post-expert preservation requires the bound isolated mode.");
}

#[test]
fn correction_requires_its_own_scope_and_is_not_an_approval() {
    let mut fixture = Fixture::new();
    let before = fixture.journal.snapshot().unwrap();
    let error = fixture
        .answer("correct\nlabel: fix-reviewed\nbrief: fix.md\npath: unrelated.bin\n")
        .err()
        .expect("out-of-scope decision refused");
    assert_eq!(error.0, "Post-expert correction scope is invalid.");
    assert_eq!(fixture.journal.snapshot().unwrap(), before);

    let reply = fixture
        .answer("correct\nlabel: fix-reviewed\nbrief: fix.md\npath: code.bin\n")
        .unwrap();
    assert_eq!(reply.result["status"], "ready");
    assert!(reply.result.get("correction").is_none());
    let exit = fixture.resume(|_| Ok(())).unwrap().unwrap();
    assert_eq!(exit.code, 2);
    assert_eq!(exit.result["approved"], false);
    assert_eq!(exit.result["verdict"], "closed");
    assert_eq!(
        exit.result["correction"],
        json!({
            "status": "not_started",
            "sourceRunId": fixture.id,
            "draft": {
                "repo": fixture.project.root,
                "label": "fix-reviewed",
                "brief": "fix.md",
                "isolated": true,
                "files": [CODE],
            },
        })
    );
    assert!(!fixture.held());
    assert_eq!(fixture.project.rev("HEAD").unwrap(), fixture.base);
    assert!(!fixture
        .journal
        .snapshot()
        .unwrap()
        .iter()
        .any(|row| row["effect"] == "gateway job" || row["kind"] == "application intent"));
}
