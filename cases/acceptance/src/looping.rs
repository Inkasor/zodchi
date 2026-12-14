//! One frozen plan, fresh candidates and separate explicit transfer.
use crate::lab::*;
use serde_json::{json, Value};
const PROVE: &[&str] = &["--prove", "greeting"];
fn answer(before: &str, after: &str) -> Value {
    json!({"edits":[{"file":"app/greet.js","old":before,"new":after}]})
}
fn phase(l: &Lab, flags: &[&str]) -> Out {
    l.phase("work", &[PROVE, flags].concat())
}
fn resume(out: &Out) -> &str {
    out.stderr.split("resume key ").last().unwrap().trim()
}
pub fn run() {
    scenario(
        "One plan supports a failed check and correction, an unchanged prefix and a free transfer",
        &[622],
        || {
            let l = Lab::greeting("greeting");
            let head = l.head();
            l.replies(
                "author",
                &[answer("'hello'", "'try-again'"), answer("'hello'", "'hi'")],
            );
            let r = phase(&l, &[]).ok_json();
            assert_eq!(r["attempts"], 2);
            assert_eq!(r["skippedReview"], true);
            assert_eq!(l.head(), head);
            assert_eq!(l.read("app/greet.js"), GREET);
            assert_eq!(l.checks(), 3);
            assert_eq!(l.calls(), ["scope", "author", "author"]);
            let first = l.prompt("author", 0);
            let second = l.prompt("author", 1);
            assert!(second.starts_with(first.trim_end()));
            assert!(
                second.contains("try-again") && second.contains(r#""name":"greeting","code":1"#)
            );
            for marker in [
                "hidden-log-text",
                "UNUSED_OTHER_MARKER",
                l.dir.to_str().unwrap(),
            ] {
                assert!(!second.contains(marker));
            }
            let id = r["key"].as_str().unwrap();
            let saved = l.cli(&["project", "history", id]).ok_json();
            assert_eq!(saved["session"]["attempts"], 2);
            assert_eq!(saved["session"]["nextAction"], "transfer");
            let t = phase(&l, &["--resume", id, "--commit"]).ok_json();
            assert_eq!(t["commit"], l.head());
            assert_ne!(head, l.head());
            assert_eq!(l.read("app/greet.js"), PATCHED);
            assert_eq!(l.calls(), ["scope", "author", "author"]);
            assert_eq!(l.checks(), 4);
            l.clean();
        },
    );
    scenario(
        "Three total attempts survive resume. A normal resume cannot reset the cap",
        &[623],
        || {
            let l = Lab::greeting("greeting");
            l.replies("author", &[answer("'hello'", "'try-again'")]);
            let result = phase(&l, &[]);
            result.fail();
            assert!(result.stderr.contains("attempt limit"), "{}", result.stderr);
            let id = resume(&result);
            let state = l.cli(&["project", "history", id]).ok_json();
            assert_eq!(state["session"]["nextAction"], "attempt-limit");
            assert_eq!(state["session"]["attempts"], 3);
            for flags in [vec!["--resume", id], vec!["--resume", id, "--commit"]] {
                phase(&l, &flags).fail();
            }
            assert_eq!(l.calls(), ["scope", "author", "author", "author"]);
            assert_eq!(l.checks(), 4);
            assert_eq!(l.read("app/greet.js"), GREET);
            l.clean();
        },
    );
    scenario(
        "A literal miss can be repaired but a broken runner stops immediately",
        &[624],
        || {
            let l = Lab::greeting("greeting");
            l.replies(
                "author",
                &[answer("not there", "'oops'"), answer("'hello'", "'hi'")],
            );
            let r = phase(&l, &[]).ok_json();
            assert_eq!(r["attempts"], 2);
            assert_eq!(l.checks(), 2);
            assert!(l.prompt("author", 1).contains(r#""phase":"edit""#));
            assert_eq!(l.calls(), ["scope", "author", "author"]);
            l.clean();
            let bad = Lab::greeting("fatal-after-edit");
            let failure = phase(&bad, &[]);
            failure.fail();
            assert!(failure.stderr.contains("127"));
            assert_eq!(bad.calls(), ["scope", "author"]);
            assert_eq!(bad.checks(), 2);
            bad.clean();
        },
    );
}
