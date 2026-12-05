use super::super::owner_io::answer_form;
use super::super::review_repair_checks::{rr_checks_step, RrCheckKey};
use super::super::review_repair_writer::{
    rr_record_writer_binding, rr_scope_reply, rr_writer_approved, rr_writer_binding, RrWriterSource,
};
use super::status_fixtures::{check_key, done, Fixture, ID};
use super::{
    rr_fix_grant, rr_fix_reply, rr_fix_wait, rr_parse_fix, rr_reply_action, RrFixGrant,
    RrReplyAction,
};
use serde_json::json;

const FIX_COMMAND: &str = "zodchi flow reply rr-replies --file <answer.txt>";
const SCOPE_COMMAND: &str = "zodchi flow reply rr-replies --allow-files <file.json>";
const CLOSE_COMMAND: &str = "zodchi flow close rr-replies --reason <text>";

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
