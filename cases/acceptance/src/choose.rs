//! An agent arriving with no session context can discover the cheapest useful command.
use crate::lab::*;
use serde_json::json;
pub fn run() {
    scenario("The read-only guide distinguishes prepared edits, one writer and the reviewed plan without granting trust",&[641],||{
 let l=Lab::greeting("greeting");
 let answer=l.cli(&["project","guide",PROFILE]).ok_json();
 let rules=answer["rules"].to_string();
 for word in ["project apply","--with","--adaptive","--brief","--manual","--prove","--review","--test-file","--approve-test","--regression","--commit","SHA","3"]{assert!(rules.contains(word),"missing {word} in {rules}");}
 assert_eq!(answer["readOnly"],true);
 assert_eq!(l.checks(),0);
 assert!(l.calls().is_empty());
 l.clean();
 });
    scenario(
        "An unapproved test is never described as a resume or a transfer without inspection",
        &[642],
        || {
            let l = Lab::greeting("planned");
            l.write("checks/keep.txt", "ok");
            l.commit();
            l.replies("scope",&[json!({"steps":["greet"],"files":["app/greet.js"],"create":[],"risk":false,"test":"// NEW_TEST_MARKER\n"})]);
            let r = l
                .phase(
                    "work",
                    &["--test-file", "checks/new.rs", "--prove", "greeting"],
                )
                .ok_json();
            let out = l.cli(&["project", "guide", PROFILE]);
            let answer = out.ok_json();
            assert_eq!(answer["history"][0]["nextAction"], "approve-test");
            let next = answer["next"].as_str().unwrap();
            assert!(
                next.contains("--approve-test")
                    && next.contains("SHA")
                    && next.contains(r["key"].as_str().unwrap()),
                "{next}"
            );
            assert!(!out.stdout.contains("NEW_TEST_MARKER") && !next.contains("--commit"));
            assert!(
                next.contains("--resume") && !next.contains("project history"),
                "history has no proposed source, {next}"
            );
            let store = crate::history::store(&l);
            let limit = crate::history::session(
                &store,
                json!({"attempts":3}),
                json!({"work":{"prove":"greeting"}}),
                true,
            );
            let exhausted = l.cli(&["project", "guide", PROFILE]).ok_json();
            assert!(exhausted["next"].as_str().unwrap().contains(&limit));
            let finished = crate::history::session(
                &store,
                json!({"commit":"a".repeat(40)}),
                json!({"work":{"prove":"greeting"}}),
                true,
            );
            let latest = l.cli(&["project", "guide", PROFILE]).ok_json();
            assert_eq!(latest["history"][0]["key"], finished);
            assert!(!latest["next"].as_str().unwrap().contains(&limit));
            assert!(latest["next"]
                .as_str()
                .unwrap()
                .contains(r["key"].as_str().unwrap()));
            assert_eq!(l.checks(), 0);
            assert_eq!(l.calls(), ["scope"]);
            l.clean();
        },
    );
}
