use super::super::owner_io::answer_form;
use super::super::review_repair_checks::{rr_apply_fix_step, rr_checks_step, RrCheckKey};
use super::super::review_repair_effects::rr_apply_step;
use super::super::review_repair_episode::{RrApplyKind, RrEpisodeId, RrReceiptId};
use super::super::review_repair_writer::{
    rr_record_writer_binding, rr_scope_reply, rr_writer_approved, rr_writer_binding, RrWriterSource,
};
use super::super::{sha256_hex, Git, Journal};
use super::{
    rr_fix_grant, rr_fix_reply, rr_fix_wait, rr_parse_fix, rr_reply_action, RrFixGrant,
    RrReplyAction,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const ID: &str = "rr-replies";
const REPO: &str = "fixture-repo";
const FIX_COMMAND: &str = "zodchi flow reply rr-replies --file <answer.txt>";
const SCOPE_COMMAND: &str = "zodchi flow reply rr-replies --allow-files <file.json>";
const CLOSE_COMMAND: &str = "zodchi flow close rr-replies --reason <text>";

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let number = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("zodchi-rr-replies-{}-{number}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("Cannot create fixture: {error}"),
            }
        }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn done(journal: &mut Journal, step: &str, result: Value) -> RrReceiptId {
    let digest = sha256_hex(result.to_string());
    journal
        .append(json!({
            "kind": "done", "step": step, "round": 1, "attempt": 1, "result": result,
        }))
        .unwrap();
    RrReceiptId {
        seq: journal.events().last().unwrap()["seq"].as_u64().unwrap(),
        digest,
    }
}

struct Fixture {
    journal: Journal,
    episode: RrEpisodeId,
    tree: String,
    used: u32,
    last_fix: Option<RrReceiptId>,
    failed: RrReceiptId,
    _root: TempRoot,
}

impl Fixture {
    fn new(used: u32, protected: bool) -> Self {
        let root = TempRoot::new();
        let repo = root.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init"]).unwrap();
        git.run(&["config", "--local", "user.name", "Fixture"])
            .unwrap();
        git.run(&["config", "--local", "user.email", "fixture@localhost"])
            .unwrap();
        git.run(&["commit", "--allow-empty", "--no-gpg-sign", "-m", "fixture"])
            .unwrap();
        let parent = git.rev("HEAD").unwrap();
        let before_tree = git.rev("HEAD^{tree}").unwrap();
        fs::write(repo.join("claimed.txt"), b"failed candidate\n").unwrap();
        git.run(&["add", "--", "claimed.txt"]).unwrap();
        let tree = git.run(&["write-tree"]).unwrap().trim().to_string();
        assert_ne!(tree, before_tree);

        let mut journal = Journal::create(&root.0.join("home"), ID, &json!({})).unwrap();
        // The reply layer consumes an admitted episode; this is not an admission fixture.
        let apply = done(
            &mut journal,
            &rr_apply_step(1),
            json!({ "tree": before_tree }),
        );
        let last_fix = (used != 0).then(|| {
            done(
                &mut journal,
                &rr_apply_fix_step(1, used),
                json!({ "tree": tree }),
            )
        });
        let step = rr_checks_step(1, used);
        let binding = json!({
            "step": step, "round": 1, "fixesUsed": used, "parent": parent, "tree": tree,
            "apply": { "seq": apply.seq, "digest": apply.digest },
            "fix": last_fix.as_ref().map(|id| json!({ "seq": id.seq, "digest": id.digest })),
        });
        journal
            .append(json!({
                "kind": "rr check bound", "step": step, "round": 1, "attempt": 1,
                "digest": sha256_hex(binding.to_string()), "binding": binding,
            }))
            .unwrap();
        let result = if protected {
            json!({
                "tree": tree, "ok": false, "refused": "protected", "paths": ["claimed.txt"],
                "evidence": [],
            })
        } else {
            journal
                .append(json!({
                    "kind": "intent", "step": step, "round": 1, "attempt": 1,
                    "effect": "run checks", "digest": sha256_hex(&tree), "tree": tree,
                }))
                .unwrap();
            json!({ "tree": tree, "ok": false, "evidence": [{ "exitCode": 1 }] })
        };
        let failed = done(&mut journal, &step, result);
        Self {
            journal,
            episode: RrEpisodeId {
                kind: RrApplyKind::Reviewer,
                round: 1,
                parent,
                before_tree,
                repo_norm: REPO.into(),
                claimed: BTreeMap::from([("claimed.txt".into(), false)]),
                source_step: "decision".into(),
                source_seq: 1,
                intent: RrReceiptId {
                    seq: 2,
                    digest: "a".repeat(64),
                },
                apply,
            },
            tree,
            used,
            last_fix,
            failed,
            _root: root,
        }
    }
}

fn check_key<'a>(
    episode: &'a RrEpisodeId,
    tree: &'a str,
    used: u32,
    last_fix: Option<&'a RrReceiptId>,
) -> RrCheckKey<'a> {
    RrCheckKey {
        round: episode.round,
        fixes_used: used,
        parent: &episode.parent,
        tree,
        apply_seq: episode.apply.seq,
        apply_digest: &episode.apply.digest,
        last_fix: last_fix.map(|id| (id.seq, id.digest.as_str())),
    }
}

#[test]
fn a_fix_grant_replays_only_for_the_original_failed_checkpoint() {
    let mut f = Fixture::new(0, false);
    let key = check_key(&f.episode, &f.tree, f.used, f.last_fix.as_ref());
    let wait = rr_fix_wait(&mut f.journal, &key, &f.failed).unwrap();
    assert_eq!(rr_fix_wait(&mut f.journal, &key, &f.failed).unwrap(), wait);
    assert_eq!(rr_fix_grant(&f.journal, &key, &f.failed).unwrap(), None);

    let form = answer_form(ID, &json!({}), &wait, 100, 200).unwrap();
    assert_eq!(form["command"], FIX_COMMAND);
    assert_eq!(form["options"], json!(["fix"]));
    assert_eq!(form["maxAdditional"], 3);
    let grant = rr_parse_fix("fix 2\r\ndirection: Keep the interface.\r\n", 3, 100, 200).unwrap();
    assert_eq!(
        grant,
        RrFixGrant {
            turns: 2,
            direction: Some("Keep the interface.".into()),
        }
    );

    let receipt = rr_fix_reply(&f.journal, &wait, &grant).unwrap();
    assert_eq!(receipt["kind"], "rr fix grant");
    assert_eq!(receipt["waitingSeq"], wait["seq"]);
    f.journal.append(receipt.clone()).unwrap();
    assert_eq!(f.journal.attempt(&rr_checks_step(1, 0)), 1);
    assert_eq!(
        rr_fix_grant(&f.journal, &key, &f.failed).unwrap(),
        Some(grant.clone())
    );
    assert!(rr_fix_reply(&f.journal, &wait, &grant).is_err());

    let wrong_digest = "b".repeat(64);
    let wrong = RrCheckKey {
        apply_digest: &wrong_digest,
        ..key
    };
    assert!(rr_fix_grant(&f.journal, &wrong, &f.failed).is_err());
    let key = check_key(&f.episode, &f.tree, f.used, f.last_fix.as_ref());
    f.journal.append(receipt).unwrap();
    assert!(rr_fix_grant(&f.journal, &key, &f.failed).is_err());
}

#[test]
fn exhausted_and_protected_checks_do_not_offer_fixes() {
    let mut f = Fixture::new(3, false);
    let key = check_key(&f.episode, &f.tree, f.used, f.last_fix.as_ref());
    let wait = rr_fix_wait(&mut f.journal, &key, &f.failed).unwrap();
    let form = answer_form(ID, &json!({}), &wait, 100, 200).unwrap();
    assert!(form.get("command").is_none());
    assert_eq!(form["options"], json!([]));
    let refusal = rr_reply_action(ID, &wait, Some("answer.txt"), None, false)
        .err()
        .unwrap();
    assert!(refusal.0.contains(CLOSE_COMMAND));
    let grant = RrFixGrant {
        turns: 1,
        direction: None,
    };
    assert!(rr_fix_reply(&f.journal, &wait, &grant).is_err());
    assert_eq!(rr_fix_grant(&f.journal, &key, &f.failed).unwrap(), None);

    let mut f = Fixture::new(0, true);
    let key = check_key(&f.episode, &f.tree, f.used, f.last_fix.as_ref());
    let count = f.journal.events().len();
    assert!(rr_fix_wait(&mut f.journal, &key, &f.failed).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn invalid_fix_answers_have_no_alternative_reply_channel() {
    let wait = json!({ "reason": "rr fix limit", "fixesUsed": 2 });
    assert!(matches!(
        rr_reply_action(ID, &wait, Some("answer.txt"), None, false).unwrap(),
        RrReplyAction::Fix("answer.txt")
    ));
    for (file, scope, other) in [
        (None, None, false),
        (None, Some("paths.json"), false),
        (Some("answer.txt"), Some("paths.json"), false),
        (Some("answer.txt"), None, true),
    ] {
        let refusal = rr_reply_action(ID, &wait, file, scope, other)
            .err()
            .unwrap();
        assert!(refusal.0.contains(FIX_COMMAND));
    }
    for text in [
        "expert",
        "fix",
        "fix 0",
        "fix 2",
        "fix 01",
        "fix 1\ndirection: ",
        "fix 1\ndirection: first\ndirection: second",
        "fix 1\0",
    ] {
        assert!(rr_parse_fix(text, 1, 100, 200).is_err(), "{text:?}");
    }
    let text = "fix 1\ndirection: é";
    assert!(rr_parse_fix(text, 1, 100, text.len() - 1).is_err());
    assert!(rr_parse_fix(text, 1, text.chars().count() - 1, 200).is_err());
}

#[test]
fn scope_reply_is_consumed_by_the_landed_writer_reader_only_for_its_wait() {
    let mut f = Fixture::new(0, false);
    let binding = rr_writer_binding(
        &f.journal,
        RrWriterSource::Fix {
            episode: &f.episode,
            number: 1,
            failed_tree: &f.tree,
            failed: &f.failed,
        },
    )
    .unwrap();
    rr_record_writer_binding(&mut f.journal, &binding).unwrap();
    let turn = format!("{} continue 1", binding.step);
    done(&mut f.journal, &turn, json!({ "status": "done" }));
    f.journal
        .append(json!({
            "kind": "scope allowed", "step": binding.apply_step, "round": 1,
            "attempt": 1, "files": ["legacy.txt"],
        }))
        .unwrap();
    let files = json!(["extra.txt"]);
    f.journal
        .append(json!({
            "kind": "waiting", "reason": "rr writer scope", "step": binding.apply_step,
            "round": 1, "attempt": 1, "writerStep": binding.step, "turn": turn,
            "writerAttempt": 1, "bindingDigest": binding.digest, "scope": files,
        }))
        .unwrap();
    let wait = f.journal.events().last().unwrap().clone();

    let form = answer_form(ID, &json!({}), &wait, 100, 200).unwrap();
    assert_eq!(form["command"], SCOPE_COMMAND);
    assert!(form.get("textCommand").is_none());
    assert!(matches!(
        rr_reply_action(ID, &wait, None, Some("paths.json"), false).unwrap(),
        RrReplyAction::Scope("paths.json")
    ));
    let refusal = rr_reply_action(ID, &wait, Some("answer.txt"), Some("paths.json"), false)
        .err()
        .unwrap();
    assert!(refusal.0.contains(SCOPE_COMMAND));
    assert!(rr_writer_approved(&f.journal, &binding).unwrap().is_empty());
    assert!(rr_scope_reply(&f.journal, &wait, &json!(["legacy.txt"])).is_err());
    let mut other = wait.clone();
    other["bindingDigest"] = json!("c".repeat(64));
    assert!(rr_scope_reply(&f.journal, &other, &files).is_err());

    let receipt = rr_scope_reply(&f.journal, &wait, &files).unwrap();
    assert_eq!(receipt["kind"], "rr writer scope approved");
    assert_eq!(receipt["waitingSeq"], wait["seq"]);
    assert!(receipt.get("allowCheckChanges").is_none());
    f.journal.append(receipt).unwrap();
    assert_eq!(
        rr_writer_approved(&f.journal, &binding).unwrap(),
        vec!["extra.txt"]
    );
    assert!(rr_scope_reply(&f.journal, &wait, &files).is_err());
}

#[test]
fn apply_refusal_is_not_a_scope_or_text_question() {
    let wait = json!({ "reason": "rr apply refusal", "scope": ["not-an-offer.txt"] });
    let form = answer_form(ID, &json!({}), &wait, 100, 200).unwrap();
    assert_eq!(
        form["command"],
        "zodchi flow code-package --resume rr-replies --detach"
    );
    assert!(form.get("textCommand").is_none());
    assert_eq!(form["options"], json!([]));
    for (file, scope) in [(Some("answer.txt"), None), (None, Some("paths.json"))] {
        let refusal = rr_reply_action(ID, &wait, file, scope, false)
            .err()
            .unwrap();
        assert!(refusal.0.contains(CLOSE_COMMAND));
    }
}
