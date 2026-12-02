use super::super::{
    rr_commit_effect, rr_inspect_saved_commit, RrCommitInput, RrCommitPort, RrCommitted,
    RrSavedCommitInput,
};
use super::RrPublication;
use crate::code_package::{
    patch,
    review_repair_checks::{rr_checks_step, rr_commit_step, rr_read_check_chain, RrCheckChain},
    review_repair_effects::{rr_apply_step, RrInput},
    review_repair_episode::{
        rr_test_checked, RrApplied, RrApplyKind, RrChecked, RrEpisodeId, RrReceiptId,
    },
    review_repair_pin::{rr_inspect_pin, rr_pin, RrPinKey, RrPinKind},
    review_repair_writer::{
        rr_record_writer_binding, rr_writer_binding, rr_writer_receipt, RrWriterSource,
    },
    review_repair_writer_apply::{
        rr_apply_writer_effect, rr_read_writer_apply, RrWriterApplyChain, RrWriterApplyPort,
    },
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fmt::Write as _, fs, path::PathBuf};
use zodchi_core::util::{fail, sha256_hex, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

const ID: &str = "rr-inspect-test";
const ROUND: u32 = 2;
const BRANCH: &str = "refs/heads/main";
const FILE: &str = "file.txt";
const MESSAGE: &str = "Fixture: round 2\n\nVerified: none\n";
const BEFORE: &[u8] = b"before\n";
const AFTER: &[u8] = b"checked\n";

fn tree(git: &Git, bytes: &[u8]) -> String {
    let blob = git
        .run_env(&["hash-object", "-w", "--stdin"], &[], Some(bytes))
        .unwrap();
    let entry = format!("100644 blob {}\t{FILE}\n", blob.trim());
    git.run_env(&["mktree"], &[], Some(entry.as_bytes()))
        .unwrap()
        .trim()
        .to_string()
}

fn commit(git: &Git, tree: &str, parents: &[&str], message: &str) -> String {
    let mut raw = format!("tree {tree}\n");
    for parent in parents {
        writeln!(&mut raw, "parent {parent}").unwrap();
    }
    raw.push_str("author Commit Test <fixture@localhost> 1 +0000\n");
    raw.push_str("committer Commit Test <fixture@localhost> 1 +0000\n\n");
    raw.push_str(message);
    git.run_env(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        &[],
        Some(raw.as_bytes()),
    )
    .unwrap()
    .trim()
    .to_string()
}

fn append(journal: &mut Journal, row: Value) -> u64 {
    journal.append(row).unwrap();
    journal.events().last().unwrap()["seq"].as_u64().unwrap()
}

fn done(journal: &mut Journal, step: &str, result: &Value) -> RrReceiptId {
    let seq = append(
        journal,
        json!({
            "kind": "done", "step": step, "round": ROUND, "attempt": 1, "result": result,
        }),
    );
    RrReceiptId {
        seq,
        digest: sha256_hex(result.to_string()),
    }
}

fn remove_last_done(journal: &mut Journal, step: &str) -> Value {
    let (last, prefix) = journal.events().split_last().unwrap();
    assert_eq!(last["kind"], "done");
    assert_eq!(last["step"], step);
    let result = last["result"].clone();
    let lines: Vec<_> = prefix.iter().map(Value::to_string).collect();
    journal
        .write_text("events.jsonl", &(lines.join("\n") + "\n"))
        .unwrap();
    journal.load_for_shutdown().unwrap();
    result
}

fn index_paths(git: &Git, claimed: &[String], parent: &str, made: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for path in claimed {
        if git.exists_at(parent, path)? || git.exists_at(made, path)? {
            paths.push(path.clone());
        }
    }
    Ok(paths)
}

struct Fixture {
    root: PathBuf,
    git: Git,
    project: Option<Git>,
    journal: Journal,
    parent: String,
    before: String,
    after: String,
}

impl Fixture {
    fn new(isolated: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-inspect-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        let init = |name: &str| {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            let git = Git::new(&path);
            git.run(&["init", "--quiet", "--object-format=sha1", "--template="])
                .unwrap();
            git.run(&["config", "user.name", "Commit Test"]).unwrap();
            git.run(&["config", "user.email", "fixture@localhost"])
                .unwrap();
            git.run(&["config", "core.autocrlf", "false"]).unwrap();
            git.run(&["symbolic-ref", "HEAD", BRANCH]).unwrap();
            git
        };
        let git = init("stage");
        let project = isolated.then(|| init("project"));
        let before = tree(&git, BEFORE);
        let parent = commit(&git, &before, &[], "Base\n");
        for repo in std::iter::once(&git).chain(project.iter()) {
            assert_eq!(tree(repo, BEFORE), before);
            assert_eq!(commit(repo, &before, &[], "Base\n"), parent);
            repo.run(&["update-ref", "--create-reflog", BRANCH, &parent])
                .unwrap();
            repo.run(&["read-tree", &parent]).unwrap();
            fs::write(repo.root.join(FILE), BEFORE).unwrap();
        }
        let after = tree(&git, AFTER);
        fs::write(git.root.join(FILE), AFTER).unwrap();
        let journal = Journal::create(&root.join("home"), ID, &json!({})).unwrap();
        Self {
            root,
            git,
            project,
            journal,
            parent,
            before,
            after,
        }
    }

    fn source(&mut self, tree: &str) -> RrApplied {
        let source = done(&mut self.journal, "decision", &json!({}));
        let intent = RrReceiptId {
            seq: append(
                &mut self.journal,
                json!({
                    "kind": "intent", "step": rr_apply_step(ROUND),
                    "round": ROUND, "attempt": 1,
                }),
            ),
            digest: sha256_hex("fixture apply intent"),
        };
        let apply = done(
            &mut self.journal,
            &rr_apply_step(ROUND),
            &json!({ "tree": self.before }),
        );
        RrApplied {
            episode: RrEpisodeId {
                kind: RrApplyKind::Reviewer,
                round: ROUND,
                parent: self.parent.clone(),
                before_tree: self.before.clone(),
                repo_norm: "fixture".into(),
                claimed: [(FILE.into(), false)].into(),
                source_step: "decision".into(),
                source_seq: source.seq,
                intent,
                apply,
            },
            tree: tree.to_string(),
        }
    }

    fn bind_check(&mut self, applied: &RrApplied) -> String {
        let step = rr_checks_step(ROUND, 0);
        let apply = &applied.episode.apply;
        let binding = json!({
            "step": step, "round": ROUND, "fixesUsed": 0, "parent": self.parent,
            "tree": applied.tree, "apply": { "seq": apply.seq, "digest": apply.digest },
            "fix": null,
        });
        append(
            &mut self.journal,
            json!({
                "kind": "rr check bound", "step": step, "round": ROUND, "attempt": 1,
                "digest": sha256_hex(binding.to_string()), "binding": binding,
            }),
        );
        step
    }

    fn checked(&mut self, unchanged: bool) -> RrChecked {
        let tree = if unchanged { &self.before } else { &self.after }.clone();
        let applied = self.source(&tree);
        let step = self.bind_check(&applied);
        let result = json!({ "ok": true, "tree": tree, "evidence": [] });
        let check = done(&mut self.journal, &step, &result);
        rr_test_checked(&applied, step, check, result).unwrap()
    }

    fn publish(&mut self, checked: &RrChecked) -> Result<RrCommitted> {
        let head = self.parent.clone();
        let paths = [FILE.to_string()];
        let input = RrCommitInput {
            round: ROUND,
            head: &head,
            branch: BRANCH,
            repo_norm: "fixture",
            claimed: &paths,
            exec: &[],
            isolated: self.project.is_some(),
            message: MESSAGE,
        };
        rr_commit_effect(self, &input, checked)
    }

    fn inspect(&self, checked: &RrChecked) -> RrPublication {
        let RrCheckChain::Complete(check) =
            rr_read_check_chain(&self.git, &self.journal, ROUND, 0, &self.parent)
        else {
            panic!("the checked-commit fixture must have a complete checkpoint");
        };
        let paths = [FILE.to_string()];
        rr_inspect_saved_commit(
            &self.git,
            self.project.as_ref(),
            &self.journal,
            &RrSavedCommitInput {
                branch: BRANCH,
                episode: &checked.proof().episode,
                claimed: &paths,
                exec: &[],
                isolated: self.project.is_some(),
            },
            &check,
            index_paths,
        )
    }

    fn pending(&mut self, checked: &RrChecked, made: &str, paths: Option<Value>) -> String {
        let proof = checked.proof();
        let e = &proof.episode;
        let root = fs::canonicalize(&self.git.root).unwrap();
        let binding = json!({
            "root": root.to_str().unwrap(), "mode": "branch", "branch": BRANCH, "ref": BRANCH,
            "old": e.parent, "commit": made, "tree": proof.tree, "message": MESSAGE,
            "paths": [FILE], "exec": [],
            "episode": {
                "kind": "reviewer", "round": e.round, "parent": e.parent, "beforeTree": e.before_tree,
                "repoNorm": e.repo_norm, "claimed": e.claimed,
                "source": { "step": e.source_step, "seq": e.source_seq },
                "intent": { "seq": e.intent.seq, "digest": e.intent.digest },
                "apply": { "seq": e.apply.seq, "digest": e.apply.digest },
            },
            "check": {
                "step": proof.check_step, "attempt": proof.check_attempt,
                "seq": proof.check.seq, "digest": proof.check.digest, "fix": null,
                "fixesUsed": proof.fixes_used,
            },
        });
        let digest = sha256_hex(binding.to_string());
        let step = rr_commit_step(ROUND);
        let seq = append(
            &mut self.journal,
            json!({
                "kind": "intent", "effect": "rr commit", "step": step,
                "round": ROUND, "attempt": 1, "digest": digest, "binding": binding,
            }),
        );
        if let Some(paths) = paths {
            append(
                &mut self.journal,
                json!({
                    "kind": "index planned", "step": step, "round": ROUND, "attempt": 1,
                    "intentSeq": seq, "intentDigest": digest, "paths": paths,
                }),
            );
        }
        format!("zodchi rr {ID} {seq} {digest}")
    }

    fn move_ref(&self, old: &str, new: &str, marker: &str) {
        self.git
            .run(&[
                "update-ref",
                "--create-reflog",
                "--no-deref",
                "-m",
                marker,
                BRANCH,
                new,
                old,
            ])
            .unwrap();
    }

    fn snapshot(&self) -> Vec<Vec<u8>> {
        let mut bytes = vec![fs::read(self.journal.file("events.jsonl")).unwrap()];
        for git in std::iter::once(&self.git).chain(self.project.iter()) {
            let dot = git.root.join(".git");
            bytes.push(fs::read(dot.join("index")).unwrap());
            bytes.push(fs::read(git.root.join(FILE)).unwrap());
            bytes.push(fs::read(dot.join("logs").join("refs").join("heads").join("main")).unwrap());
            bytes.push(
                git.run(&[
                    "for-each-ref",
                    "--format=%(refname) %(objectname) %(symref)",
                ])
                .unwrap()
                .into_bytes(),
            );
        }
        bytes
    }
}

impl RrCommitPort for Fixture {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal) {
        (&self.git, self.project.as_ref(), &mut self.journal)
    }

    fn owns(&mut self, _step: &str) -> Result<()> {
        assert_eq!(self.git.branch().unwrap().as_deref(), Some(BRANCH));
        Ok(())
    }

    fn index_paths(&self, parent: &str, made: &str) -> Result<Vec<String>> {
        index_paths(&self.git, &[FILE.into()], parent, made)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn conflict(state: RrPublication, text: &str) {
    let RrPublication::Conflict(error) = state else {
        panic!("expected conflicting publication evidence: {text}");
    };
    assert_eq!(error.0, text);
}

#[test]
fn branch_inspection_distinguishes_the_index_cut_ref_cut_and_completion() {
    let mut f = Fixture::new(false);
    let _lock = f.journal.lock().unwrap();
    let checked = f.checked(false);
    let made = commit(&f.git, &f.after, &[&f.parent], MESSAGE);
    let before = f.snapshot();
    assert!(matches!(f.inspect(&checked), RrPublication::Missing));
    assert_eq!(f.snapshot(), before);

    let marker = f.pending(&checked, &made, Some(json!([FILE])));
    let before = f.snapshot();
    let RrPublication::IntentOnly {
        intent,
        index_planned: true,
        expected: Some(expected),
    } = f.inspect(&checked)
    else {
        panic!("an index plan without a ref move is not publication");
    };
    assert_eq!(expected["commit"], made);
    assert_eq!(expected["intentSeq"], intent.seq);
    assert_eq!(f.snapshot(), before);

    f.git.reset_index_paths(&made, &[FILE.into()]).unwrap();
    f.move_ref(&f.parent, &made, &marker);
    fs::write(f.git.root.join(FILE), b"later staging\n").unwrap();
    f.git.run(&["add", "--", FILE]).unwrap();
    f.journal.load_for_shutdown().unwrap();
    let before = f.snapshot();
    let RrPublication::Published(publication) = f.inspect(&checked) else {
        panic!("the ref move must be proved without settling its receipt");
    };
    assert_eq!(publication.receipt, expected);
    assert_eq!(publication.intent, intent);
    assert_eq!(f.snapshot(), before);

    let committed = f.publish(&checked).unwrap();
    let before = f.snapshot();
    let RrPublication::Complete { publication, done } = f.inspect(&checked) else {
        panic!("settled publication must survive unrelated staging");
    };
    assert_eq!(publication.receipt, committed.receipt);
    assert_eq!(
        done.seq,
        f.journal.last_event().unwrap()["seq"].as_u64().unwrap()
    );
    assert_eq!(done.digest, sha256_hex(committed.receipt.to_string()));
    assert_eq!(f.snapshot(), before);
}

#[test]
fn branch_proof_requires_the_bound_plan_headers_and_exact_latest_unique_transition() {
    for (case, text) in [
        ("foreign", "Unproved repair transition."),
        ("no plan", "Unproved repair transition."),
        ("outside plan", "Invalid index plan paths."),
        ("old", "Invalid repair transition."),
        ("new", "Invalid repair transition."),
        ("latest", "Repair transition is not latest."),
        ("duplicate", "Duplicate repair transition."),
        ("merge", "Repair commit headers differ."),
    ] {
        let mut f = Fixture::new(false);
        let _lock = f.journal.lock().unwrap();
        let checked = f.checked(false);
        let other = commit(&f.git, &f.before, &[], "Other base\n");
        let parents = if case == "merge" {
            vec![f.parent.as_str(), other.as_str()]
        } else {
            vec![f.parent.as_str()]
        };
        let made = commit(&f.git, &f.after, &parents, MESSAGE);
        let paths = match case {
            "no plan" => None,
            "outside plan" => Some(json!(["outside.txt"])),
            _ => Some(json!([FILE])),
        };
        let marker = f.pending(&checked, &made, paths);
        match case {
            "foreign" => f.move_ref(&f.parent, &made, "foreign update"),
            "old" => {
                f.move_ref(&f.parent, &other, "foreign update");
                f.move_ref(&other, &made, &marker);
            }
            "new" => {
                f.move_ref(&f.parent, &other, &marker);
                f.move_ref(&other, &made, "foreign update");
            }
            "latest" | "duplicate" => {
                f.move_ref(&f.parent, &made, &marker);
                f.move_ref(&made, &f.parent, "foreign update");
                let message = if case == "duplicate" {
                    &marker
                } else {
                    "foreign update"
                };
                f.move_ref(&f.parent, &made, message);
            }
            _ => f.move_ref(&f.parent, &made, &marker),
        }
        let before = f.snapshot();
        conflict(f.inspect(&checked), text);
        assert_eq!(f.snapshot(), before, "{case}");
    }
}

#[test]
fn isolated_publication_needs_the_outer_receipt_and_its_ordered_completed_pin() {
    let mut f = Fixture::new(true);
    let _lock = f.journal.lock().unwrap();
    let checked = f.checked(false);
    let committed = f.publish(&checked).unwrap();
    let before = f.snapshot();
    let RrPublication::Complete { publication, .. } = f.inspect(&checked) else {
        panic!("expected a completed isolated publication");
    };
    assert_eq!(publication.receipt, committed.receipt);
    assert_eq!(f.snapshot(), before);

    let step = rr_commit_step(ROUND);
    let outer = remove_last_done(&mut f.journal, &step);
    for nested_complete in [true, false] {
        if !nested_complete {
            remove_last_done(&mut f.journal, &format!("rr pin isolated {ROUND}"));
        }
        let before = f.snapshot();
        let RrPublication::Published(publication) = f.inspect(&checked) else {
            panic!("the retained pin does not settle the outer commit");
        };
        assert_eq!(publication.receipt, outer);
        assert_eq!(f.snapshot(), before);
    }

    done(&mut f.journal, &step, &outer);
    let before = f.snapshot();
    conflict(f.inspect(&checked), "Missing completed pin.");
    assert_eq!(f.snapshot(), before);
}

#[test]
fn unchanged_completion_does_not_invent_a_publication_ref() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        let checked = f.checked(true);
        fs::write(f.git.root.join(FILE), BEFORE).unwrap();
        let committed = f.publish(&checked).unwrap();
        let before = f.snapshot();
        let RrPublication::Complete { publication, .. } = f.inspect(&checked) else {
            panic!("an unchanged checked candidate can be complete");
        };
        assert_eq!(publication.receipt, committed.receipt);
        assert_eq!(publication.receipt["unchanged"], true);
        assert_eq!(publication.receipt["commit"], f.parent);
        assert!(publication.receipt["ref"].is_null());
        assert_eq!(f.snapshot(), before);

        remove_last_done(&mut f.journal, &rr_commit_step(ROUND));
        assert!(matches!(
            f.inspect(&checked),
            RrPublication::IntentOnly {
                index_planned: false,
                ..
            }
        ));
    }
}

#[test]
fn pin_inspection_can_prove_retention_but_not_check_provenance_or_settlement() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        let step = rr_checks_step(ROUND, 3);
        let result = json!({"ok": false, "tree": f.after, "evidence": [{"exitCode": 1}]});
        let check = done(&mut f.journal, &step, &result);
        let RrCheckChain::Conflict(error) =
            rr_read_check_chain(&f.git, &f.journal, ROUND, 3, &f.parent)
        else {
            panic!("a bare pin-admissible check is not a checkpoint chain");
        };
        assert_eq!(error.0, "Invalid repair check record order.");

        let project = f.project.as_ref().unwrap_or(&f.git);
        let key = RrPinKey {
            kind: RrPinKind::Failed,
            round: ROUND,
            fixes_used: 3,
            parent: &f.parent,
            tree: &f.after,
            check_seq: check.seq,
            check_digest: &check.digest,
        };
        let inspect = |journal: &Journal| rr_inspect_pin(project, journal, &key, None);
        let before = f.snapshot();
        assert!(matches!(inspect(&f.journal), RrPublication::Missing));
        if isolated {
            assert!(project.run(&["cat-file", "-t", &f.after]).is_err());
        }
        assert_eq!(f.snapshot(), before);

        let pin = rr_pin(project, &f.git, &mut f.journal, &key, MESSAGE).unwrap();
        let before = f.snapshot();
        let RrPublication::Complete { publication, .. } = inspect(&f.journal) else {
            panic!("the project ref and pin receipt must both be proved");
        };
        assert_eq!(publication.receipt, pin);
        assert_eq!(f.snapshot(), before);
        conflict(
            rr_inspect_pin(project, &f.journal, &key, Some("another message")),
            "Repair pin intent differs.",
        );

        let pin_step = format!("rr retain failed {ROUND}.3");
        assert_eq!(remove_last_done(&mut f.journal, &pin_step), pin);
        let before = f.snapshot();
        let RrPublication::Published(publication) = inspect(&f.journal) else {
            panic!("inspection must leave the completion cut open");
        };
        assert_eq!(publication.receipt, pin);
        assert_eq!(f.snapshot(), before);

        let reference = pin["ref"].as_str().unwrap();
        project.run(&["update-ref", "-d", reference]).unwrap();
        let before = f.snapshot();
        let RrPublication::IntentOnly {
            index_planned: false,
            expected: Some(expected),
            ..
        } = inspect(&f.journal)
        else {
            panic!("the saved object is not a retention ref");
        };
        assert_eq!(expected, pin);
        assert_eq!(f.snapshot(), before);

        done(&mut f.journal, &pin_step, &pin);
        let before = f.snapshot();
        conflict(inspect(&f.journal), "Completed repair pin differs.");
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn checkpoint_reader_preserves_the_started_cut_and_rejects_a_competing_source() {
    let mut f = Fixture::new(false);
    let _lock = f.journal.lock().unwrap();
    let tree = f.after.clone();
    let applied = f.source(&tree);
    // A closure cannot tie the returned chain to its journal argument; a function item can.
    fn read<'a>(git: &Git, journal: &'a Journal, parent: &str) -> RrCheckChain<'a> {
        rr_read_check_chain(git, journal, ROUND, 0, parent)
    }
    assert!(matches!(
        read(&f.git, &f.journal, &f.parent),
        RrCheckChain::Missing
    ));

    // Script the same binding as the passing commit fixture, before its runner intent.
    let step = rr_checks_step(ROUND, 0);
    let apply = &applied.episode.apply;
    let binding = json!({
        "step": step, "round": ROUND, "fixesUsed": 0, "parent": f.parent, "tree": tree,
        "apply": { "seq": apply.seq, "digest": apply.digest }, "fix": null,
    });
    append(
        &mut f.journal,
        json!({
            "kind": "rr check bound", "step": step, "round": ROUND, "attempt": 1,
            "binding": binding, "digest": sha256_hex(binding.to_string()),
        }),
    );
    let RrCheckChain::Bound(bound) = read(&f.git, &f.journal, &f.parent) else {
        panic!("expected a binding without a runner intent");
    };
    assert_eq!(&bound.apply, apply);
    assert_eq!(bound.tree, tree);

    let started = append(
        &mut f.journal,
        json!({
            "kind": "intent", "effect": "run checks", "step": step, "round": ROUND,
            "attempt": 1, "tree": tree, "digest": sha256_hex(tree.as_bytes()),
        }),
    );
    let before = f.snapshot();
    let RrCheckChain::Started { intent_seq, .. } = read(&f.git, &f.journal, &f.parent) else {
        panic!("a runner intent is not a completed check");
    };
    assert_eq!(intent_seq, started);
    assert_eq!(f.snapshot(), before);

    let result = json!({
        "ok": false, "tree": tree, "checkout": "scripted-checkout",
        "evidence": [{"source": "args.checks", "exitCode": 7}],
    });
    let receipt = done(&mut f.journal, &step, &result);
    let before = f.snapshot();
    let RrCheckChain::Complete(completed) = read(&f.git, &f.journal, &f.parent) else {
        panic!("expected the bound failed result, not approval");
    };
    assert_eq!(completed.done(), &receipt);
    assert_eq!(completed.result(), &result);
    assert_eq!(completed.intent_seq(), Some(started));
    assert_eq!(&completed.binding().apply, apply);
    assert_eq!(f.snapshot(), before);

    done(
        &mut f.journal,
        &rr_apply_step(ROUND),
        &json!({"tree": f.before}),
    );
    let RrCheckChain::Conflict(error) = read(&f.git, &f.journal, &f.parent) else {
        panic!("the original matching source cannot hide a competing source");
    };
    assert_eq!(
        error.0,
        "Repair check source receipt is missing or changed."
    );
}

struct WriterPort<'a> {
    git: &'a Git,
    journal: &'a mut Journal,
    plan: patch::Plan,
    calls: usize,
    deny_at: Option<usize>,
}

impl RrWriterApplyPort for WriterPort<'_> {
    fn parts(&mut self) -> (&Git, &mut Journal) {
        (self.git, self.journal)
    }

    fn owns(
        &mut self,
        _: &crate::code_package::review_repair_writer::RrWriterBinding<'_>,
        _: &[String],
    ) -> Result<()> {
        self.calls += 1;
        if self.deny_at == Some(self.calls) {
            return fail("fixture ownership cut");
        }
        Ok(())
    }

    fn plan(
        &mut self,
        _: &crate::code_package::review_repair_writer::RrWriterBinding<'_>,
    ) -> Result<patch::Plan> {
        Ok(self.plan.clone())
    }
}

#[test]
fn writer_apply_reader_proves_the_saved_writer_and_tree_without_replaying_files() {
    let mut f = Fixture::new(false);
    let _lock = f.journal.lock().unwrap();
    fs::write(f.git.root.join(FILE), BEFORE).unwrap();
    let source = done(&mut f.journal, "decision", &json!({"choice": "writer"}));
    let claimed = [
        (FILE.to_string(), false),
        ("left.txt".to_string(), false),
        ("right.txt".to_string(), false),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let binding = rr_writer_binding(
        &f.journal,
        RrWriterSource::Fallback {
            round: ROUND,
            input: RrInput {
                parent: &f.parent,
                tree: &f.before,
                repo_norm: "fixture-repo",
                claimed: &claimed,
                source_step: "decision",
                source_seq: source.seq,
            },
            source: &source,
        },
    )
    .unwrap();
    rr_record_writer_binding(&mut f.journal, &binding).unwrap();
    done(
        &mut f.journal,
        &binding.step,
        &json!({"status": "more", "questions": []}),
    );
    let turn = format!("{} continue 1", binding.step);
    let result = json!({"status": "done", "summary": "collected from the continuation"});
    done(&mut f.journal, &turn, &result);
    let writer = rr_writer_receipt(&f.journal, &binding, &turn, 1, &result).unwrap();
    assert!(matches!(
        rr_read_writer_apply(&f.git, &f.journal, &binding),
        RrWriterApplyChain::Missing
    ));

    let paths = ["left.txt", "right.txt"];
    let blob = f.git.blob_of(b"new").unwrap();
    let plan = patch::Plan {
        writes: paths
            .iter()
            .map(|path| (path.to_string(), Some(b"new".to_vec())))
            .collect(),
        before: paths.iter().map(|path| (path.to_string(), None)).collect(),
        after: paths
            .iter()
            .map(|path| (path.to_string(), Some(blob.clone())))
            .collect(),
        exec: Vec::new(),
        modes: BTreeMap::new(),
    };
    let mut port = WriterPort {
        git: &f.git,
        journal: &mut f.journal,
        plan,
        calls: 0,
        deny_at: Some(2),
    };
    let error = rr_apply_writer_effect(&mut port, &binding, Some(&writer))
        .err()
        .unwrap();
    assert_eq!(error.0, "fixture ownership cut");
    port.deny_at = None;

    let before = fs::read(port.journal.file("events.jsonl")).unwrap();
    let RrWriterApplyChain::Pending {
        intent,
        writer_step,
        writer_seq,
        paths: saved_paths,
    } = rr_read_writer_apply(port.git, port.journal, &binding)
    else {
        panic!("expected a saved apply intent without completion");
    };
    assert_eq!(writer_step, turn);
    assert_eq!(writer_seq, writer.id.seq);
    assert_eq!(saved_paths, paths);
    assert!(paths.iter().all(|path| !port.git.root.join(path).exists()));
    assert_eq!(fs::read(port.journal.file("events.jsonl")).unwrap(), before);

    let applied = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
    fs::write(port.git.root.join(paths[0]), b"later work").unwrap();
    let before = fs::read(port.journal.file("events.jsonl")).unwrap();
    let RrWriterApplyChain::Complete(saved) =
        rr_read_writer_apply(port.git, port.journal, &binding)
    else {
        panic!("the apply proof is historical, not a worktree comparison");
    };
    assert_eq!(saved.done, applied.done);
    assert_eq!(saved.tree, applied.tree);
    assert_eq!(saved.intent(), &intent);
    assert_eq!(saved.writer_source(), (turn.as_str(), writer.id.seq));
    assert_eq!(fs::read(port.journal.file("events.jsonl")).unwrap(), before);
    assert_eq!(
        fs::read(port.git.root.join(paths[0])).unwrap(),
        b"later work"
    );

    let receipt = port.journal.last("done", &binding.apply_step, 1).unwrap()["result"].clone();
    done(port.journal, &binding.apply_step, &receipt);
    let RrWriterApplyChain::Conflict(error) =
        rr_read_writer_apply(port.git, port.journal, &binding)
    else {
        panic!("a duplicate completion must not replace the original");
    };
    assert_eq!(error.0, "Conflicting apply records.");
}
