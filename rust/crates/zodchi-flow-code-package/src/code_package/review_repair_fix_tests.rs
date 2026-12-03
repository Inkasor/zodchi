use super::super::super::{
    checks, patch,
    review_repair_checks::{rr_apply_fix_step, rr_checks_step, RrCheckKey, RrCheckResult},
    review_repair_effects::{rr_apply_step, rr_record_reviewer_intent, RrInput},
    review_repair_replies::{rr_answer_form, rr_fix_wait},
    review_repair_writer::{
        rr_record_writer_binding, rr_writer_binding, rr_writer_receipt, RrWriterBinding,
        RrWriterSource,
    },
    review_repair_writer_apply::{rr_apply_writer_effect, RrWriterApplyPort},
    sha256_hex, Git, Journal, Result, Run, Step,
};
use super::super::{
    rr_checked_effect, rr_reviewer_applied, RrApplied, RrChecked, RrCheckpoint, RrEpisodeId,
    RrEpisodePort, RrFixed, RrReceiptId,
};
use super::{
    classify_rr_fix, rr_retain_failed, rr_save_fix_progress, RrFixAction, RrFixAllowance,
    RrFixInput, RrFixStop,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

fn append_done(journal: &mut Journal, step: &str, result: &Value) -> RrReceiptId {
    journal
        .append(json!({
            "kind": "done", "step": step, "round": 1, "attempt": 1, "result": result
        }))
        .unwrap();
    RrReceiptId {
        seq: journal.events().last().unwrap()["seq"].as_u64().unwrap(),
        digest: sha256_hex(result.to_string()),
    }
}

fn creation(git: &Git, path: &str, bytes: &[u8]) -> patch::Plan {
    patch::Plan {
        writes: BTreeMap::from([(path.into(), Some(bytes.to_vec()))]),
        before: BTreeMap::from([(path.into(), None)]),
        after: BTreeMap::from([(path.into(), Some(git.blob_of(bytes).unwrap()))]),
        exec: vec![],
        modes: BTreeMap::new(),
    }
}

struct Fixture {
    root: PathBuf,
    git: Git,
    journal: Journal,
    applied: RrApplied,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = checks::temp_dir(name, "rr-fix").unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet"]).unwrap();
        git.run(&["config", "user.name", "Fixture"]).unwrap();
        git.run(&["config", "user.email", "fixture@localhost"])
            .unwrap();
        fs::write(repo.join("base.txt"), b"base\n").unwrap();
        git.run(&["add", "--", "base.txt"]).unwrap();
        git.run(&["-c", "commit.gpgSign=false", "commit", "-qm", "base"])
            .unwrap();
        let parent = git.rev("HEAD").unwrap();
        let before = git.rev("HEAD^{tree}").unwrap();
        let mut journal = Journal::create(&root.join("home"), "fix-fixture", &json!({})).unwrap();
        let scratch = journal.file("tmp");
        fs::create_dir_all(&scratch).unwrap();

        let claimed = BTreeMap::from([("fix.txt".into(), false), ("review.txt".into(), false)]);
        let plan = creation(&git, "review.txt", b"reviewed\n");
        let plan_digest = sha256_hex("fixture proposal");
        let source_done = append_done(
            &mut journal,
            "decision",
            &json!({ "planDigest": plan_digest }),
        );
        let input = RrInput {
            parent: &parent,
            tree: &before,
            repo_norm: "fixture",
            claimed: &claimed,
            source_step: "decision",
            source_seq: source_done.seq,
        };
        let source =
            json!({ "step": "decision", "seq": source_done.seq, "planDigest": plan_digest });
        let data = json!({
            "round": 1, "parent": parent, "tree": before, "repoNorm": "fixture",
            "claimed": claimed, "source": source, "plan": plan.to_json()
        });
        let digest = sha256_hex(data.to_string());
        let step = rr_apply_step(1);
        rr_record_reviewer_intent(
            &mut journal,
            &step,
            1,
            1,
            json!({ "digest": digest, "data": data }),
        )
        .unwrap();
        fs::write(repo.join("review.txt"), b"reviewed\n").unwrap();
        let paths: Vec<_> = claimed.keys().cloned().collect();
        let after = git.candidate_tree(&parent, &paths, &[], &scratch).unwrap();
        append_done(
            &mut journal,
            &step,
            &json!({
                "paths": ["review.txt"], "exec": [], "claimAdded": [], "source": source,
                "tree": before, "intentDigest": digest
            }),
        );
        let applied = rr_reviewer_applied(&git, &journal, 1, &input, &after).unwrap();
        Self {
            root,
            git,
            journal,
            applied,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn key<'a>(applied: &'a RrApplied, used: u32, last_fix: Option<&'a RrReceiptId>) -> RrCheckKey<'a> {
    RrCheckKey {
        round: 1,
        fixes_used: used,
        parent: &applied.episode.parent,
        tree: &applied.tree,
        apply_seq: applied.episode.apply.seq,
        apply_digest: &applied.episode.apply.digest,
        last_fix: last_fix.map(|id| (id.seq, id.digest.as_str())),
    }
}

fn checkpoint(journal: &mut Journal, key: &RrCheckKey<'_>, exit: i32) -> RrCheckpoint {
    let step = rr_checks_step(1, key.fixes_used);
    let binding = json!({
        "step": step, "round": 1, "fixesUsed": key.fixes_used, "parent": key.parent,
        "tree": key.tree, "apply": { "seq": key.apply_seq, "digest": key.apply_digest },
        "fix": key.last_fix.map(|(seq, digest)| json!({ "seq": seq, "digest": digest }))
    });
    journal
        .append(json!({
            "kind": "rr check bound", "step": step, "round": 1, "attempt": 1,
            "digest": sha256_hex(binding.to_string()), "binding": binding
        }))
        .unwrap();
    journal
        .append(json!({
            "kind": "intent", "step": step, "round": 1, "attempt": 1, "effect": "run checks",
            "tree": key.tree, "digest": sha256_hex(key.tree)
        }))
        .unwrap();
    let result = json!({
        "ok": exit == 0, "tree": key.tree,
        "evidence": [{ "source": "args.checks", "command": "fixture", "exitCode": exit }]
    });
    let done = append_done(journal, &step, &result);
    RrCheckpoint {
        step,
        attempt: 1,
        done,
        result,
    }
}

struct ApplyPort<'a> {
    git: &'a Git,
    journal: &'a mut Journal,
    plan: Option<patch::Plan>,
    replay: bool,
}

impl RrWriterApplyPort for ApplyPort<'_> {
    fn parts(&mut self) -> (&Git, &mut Journal) {
        (self.git, self.journal)
    }

    fn owns(&mut self, _binding: &RrWriterBinding<'_>, _paths: &[String]) -> Result<()> {
        assert!(
            !self.replay,
            "a completed fix must not inspect the checkout"
        );
        Ok(())
    }

    fn plan(&mut self, _binding: &RrWriterBinding<'_>) -> Result<patch::Plan> {
        Ok(self.plan.take().expect("one fresh writer plan"))
    }
}

struct Script<'a> {
    fixture: &'a mut Fixture,
    replay: bool,
    last_fix: Option<RrReceiptId>,
}

impl RrEpisodePort for Script<'_> {
    fn check(&mut self, key: &RrCheckKey<'_>) -> RrCheckResult<RrCheckpoint> {
        assert_eq!(key.apply_seq, self.fixture.applied.episode.apply.seq);
        assert_eq!(
            key.last_fix,
            self.last_fix
                .as_ref()
                .map(|id| (id.seq, id.digest.as_str()))
        );
        assert!(key.fixes_used <= 1);
        let journal = &mut self.fixture.journal;
        if self.replay {
            let step = rr_checks_step(1, key.fixes_used);
            let row = journal.last("done", &step, 1).unwrap();
            let result = row["result"].clone();
            assert_eq!(result["tree"], key.tree);
            return Ok(RrCheckpoint {
                step,
                attempt: 1,
                done: RrReceiptId {
                    seq: row["seq"].as_u64().unwrap(),
                    digest: sha256_hex(result.to_string()),
                },
                result,
            });
        }
        Ok(checkpoint(journal, key, i32::from(key.fixes_used == 0)))
    }

    fn next_fix(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        _history: &[(Option<String>, Value)],
    ) -> RrCheckResult<RrFixed> {
        assert_eq!(used, 0);
        let key = key(&self.fixture.applied, used, None);
        let input = RrFixInput {
            episode,
            key: &key,
            failed: &failed.done,
            result: &failed.result,
            previous: None,
            wave: false,
            budgeted: false,
        };
        let journal = &mut self.fixture.journal;
        let RrFixAction::Apply { recorded, .. } =
            classify_rr_fix(journal, &input, &RrFixAllowance::new(1))?
        else {
            panic!("expected an authorized fix");
        };
        assert_eq!(recorded, self.replay);
        let binding = rr_writer_binding(
            journal,
            RrWriterSource::Fix {
                episode,
                number: 1,
                failed_tree: key.tree,
                failed: &failed.done,
            },
        )?;
        let offered = if recorded {
            None
        } else {
            rr_record_writer_binding(journal, &binding)?;
            let turn = format!("{} continue 1", binding.step);
            let result = json!({ "status": "done", "summary": "fixture repair" });
            append_done(journal, &turn, &result);
            Some(rr_writer_receipt(journal, &binding, &turn, 1, &result)?)
        };
        let git = &self.fixture.git;
        let applied = rr_apply_writer_effect(
            &mut ApplyPort {
                git,
                journal,
                plan: (!recorded).then(|| creation(git, "fix.txt", b"fixed\n")),
                replay: recorded,
            },
            &binding,
            offered.as_ref(),
        )?;
        self.last_fix = Some(applied.done.clone());
        Ok(RrFixed {
            tree: applied.tree,
            done: applied.done,
        })
    }

    fn exhausted(
        &mut self,
        _episode: &RrEpisodeId,
        _failed: &RrCheckpoint,
        _history: &[(Option<String>, Value)],
    ) -> RrCheckResult<()> {
        panic!("this episode passes after one fix");
    }
}

#[test]
fn first_passing_recheck_counts_and_replays_the_applied_fix() {
    let _: fn(&mut Run, &RrApplied) -> Step<RrChecked> = Run::rr_checked;
    let mut fixture = Fixture::new("rr-fix-replay");
    let applied = RrApplied {
        episode: fixture.applied.episode.clone(),
        tree: fixture.applied.tree.clone(),
    };
    let mut script = Script {
        fixture: &mut fixture,
        replay: false,
        last_fix: None,
    };
    let first = rr_checked_effect(&applied, &mut script).unwrap();
    assert_eq!(first.fixes_used, 1);
    assert_eq!(first.proof().last_fix, script.last_fix);
    assert_ne!(first.proof().tree, applied.tree);

    let count = script.fixture.journal.events().len();
    let path = script.fixture.git.root.join("fix.txt");
    fs::write(&path, b"unrelated live bytes\n").unwrap();
    script.replay = true;
    script.last_fix = None;
    let replay = rr_checked_effect(&applied, &mut script).unwrap();
    assert_eq!(replay.proof().check, first.proof().check);
    assert_eq!(replay.proof().last_fix, first.proof().last_fix);
    assert_eq!(replay.proof().tree, first.proof().tree);
    assert_eq!(script.fixture.journal.events().len(), count);
    assert_eq!(fs::read(path).unwrap(), b"unrelated live bytes\n");
}

#[test]
fn a_grant_cannot_authorize_an_earlier_writer_binding() {
    let mut fixture = Fixture::new("rr-fix-grant-order");
    let key = key(&fixture.applied, 0, None);
    let failed = checkpoint(&mut fixture.journal, &key, 1);
    let episode = &fixture.applied.episode;
    let input = RrFixInput {
        episode,
        key: &key,
        failed: &failed.done,
        result: &failed.result,
        previous: None,
        wave: false,
        budgeted: false,
    };
    let allowance = RrFixAllowance::new(0);
    assert!(matches!(
        classify_rr_fix(&fixture.journal, &input, &allowance).unwrap(),
        RrFixAction::Stop(RrFixStop::Wait)
    ));
    let wait = rr_fix_wait(&mut fixture.journal, &key, &failed.done).unwrap();
    let binding = rr_writer_binding(
        &fixture.journal,
        RrWriterSource::Fix {
            episode,
            number: 1,
            failed_tree: key.tree,
            failed: &failed.done,
        },
    )
    .unwrap();
    rr_record_writer_binding(&mut fixture.journal, &binding).unwrap();
    fixture
        .journal
        .append(json!({
            "kind": "rr fix grant", "step": wait["step"], "round": 1, "attempt": 1,
            "waitingSeq": wait["seq"], "fixesUsed": 0, "bindingDigest": wait["bindingDigest"],
            "check": wait["check"], "turns": 1, "fixDirection": "Keep the review change."
        }))
        .unwrap();
    assert!(classify_rr_fix(&fixture.journal, &input, &allowance).is_err());
}

#[test]
fn a_saved_no_progress_comparison_stops_without_a_fix_question() {
    let mut fixture = Fixture::new("rr-fix-no-progress");
    let start = key(&fixture.applied, 0, None);
    let previous = checkpoint(&mut fixture.journal, &start, 1);
    let step = rr_apply_fix_step(1, 1);
    let plan = patch::Plan {
        writes: BTreeMap::new(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        exec: vec![],
        modes: BTreeMap::new(),
    };
    let raw = plan.to_json();
    let name = "plans/prior-fix.json";
    fixture.journal.write_value(name, &raw).unwrap();
    let intent = json!({
        "kind": "intent", "effect": "apply patch", "step": step,
        "round": 1, "attempt": 1, "plan": name, "digest": sha256_hex(raw.to_string()),
        "paths": [], "claimAdded": []
    });
    fixture.journal.append(intent.clone()).unwrap();
    let intent_seq = fixture.journal.events().last().unwrap()["seq"]
        .as_u64()
        .unwrap();
    let fixed = append_done(
        &mut fixture.journal,
        &step,
        &json!({ "tree": start.tree, "afterTree": start.tree, "paths": [], "exec": [],
            "claimAdded": [], "intentSeq": intent_seq, "intentDigest": sha256_hex(intent.to_string()) }),
    );
    let key = key(&fixture.applied, 1, Some(&fixed));
    let failed = checkpoint(&mut fixture.journal, &key, 1);
    let input = RrFixInput {
        episode: &fixture.applied.episode,
        key: &key,
        failed: &failed.done,
        result: &failed.result,
        previous: Some(&previous.result),
        wave: false,
        budgeted: true,
    };
    let allowance = RrFixAllowance::new(3);
    assert!(matches!(
        classify_rr_fix(&fixture.journal, &input, &allowance).unwrap(),
        RrFixAction::MeasureProgress
    ));
    rr_save_fix_progress(&mut fixture.journal, &input, true).unwrap();
    let RrFixAction::Stop(stop @ RrFixStop::NoProgress) =
        classify_rr_fix(&fixture.journal, &input, &allowance).unwrap()
    else {
        panic!("expected a no-progress stop");
    };
    let pin = rr_retain_failed(
        &fixture.git,
        &fixture.git,
        &mut fixture.journal,
        &input,
        stop,
        "fixture failed repair",
    )
    .unwrap();
    assert_eq!(pin["tree"], key.tree);
    assert!(!fixture
        .journal
        .events()
        .iter()
        .any(|row| row["kind"] == "waiting"));
    let reference = pin["ref"].as_str().unwrap();
    assert_eq!(fixture.git.rev(reference).unwrap(), pin["commit"]);
}

#[test]
fn the_cap_retains_the_failed_tree_and_offers_no_reply() {
    for (name, wave) in [("rr-fix-cap-owner", false), ("rr-fix-cap-wave", true)] {
        let mut fixture = Fixture::new(name);
        let fixed = append_done(
            &mut fixture.journal,
            &rr_apply_fix_step(1, 3),
            &json!({ "tree": fixture.applied.tree, "afterTree": fixture.applied.tree }),
        );
        let key = key(&fixture.applied, 3, Some(&fixed));
        let failed = checkpoint(&mut fixture.journal, &key, 1);
        let input = RrFixInput {
            episode: &fixture.applied.episode,
            key: &key,
            failed: &failed.done,
            result: &failed.result,
            previous: None,
            wave,
            budgeted: false,
        };
        let allowance = RrFixAllowance::new(u32::MAX);
        let RrFixAction::Stop(stop) =
            classify_rr_fix(&fixture.journal, &input, &allowance).unwrap()
        else {
            panic!("the cap must stop the driver");
        };
        assert_eq!(
            stop,
            if wave {
                RrFixStop::Wave
            } else {
                RrFixStop::Wait
            }
        );
        let retained = rr_retain_failed(
            &fixture.git,
            &fixture.git,
            &mut fixture.journal,
            &input,
            stop,
            "fixture failed repair",
        )
        .unwrap();
        assert_eq!(retained["tree"], key.tree);
        let count = fixture.journal.events().len();
        assert_eq!(
            rr_retain_failed(
                &fixture.git,
                &fixture.git,
                &mut fixture.journal,
                &input,
                stop,
                "fixture failed repair",
            )
            .unwrap(),
            retained
        );
        assert_eq!(fixture.journal.events().len(), count);
        if wave {
            assert!(!fixture
                .journal
                .events()
                .iter()
                .any(|row| row["kind"] == "waiting"));
        } else {
            let wait = fixture.journal.last_event().unwrap();
            assert_eq!(wait["reason"], "rr fix limit");
            let form = rr_answer_form("fix-fixture", wait, 100, 200).unwrap();
            assert_eq!(form["options"], json!([]));
            assert!(form.get("command").is_none());
        }
    }
}
