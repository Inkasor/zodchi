//! The lead explicitly opts into adaptive routing. A test or risky scope still gets the full safeguards.
use crate::lab::*;
use serde_json::json;
fn demo(files: &[&str]) -> Lab {
    let l = Lab::greeting("greeting");
    for file in files {
        if *file != "app/greet.js" && *file != "app/other.js" {
            l.write(file, "unused");
        }
    }
    l.write(PROFILE,json!({"name":"greeting","version":1,"files":files,"checks":[l.probe("greeting","greeting")]}).to_string());
    l.commit();
    l
}
pub fn run() {
    scenario(
        "A single narrow correction uses one writer and keeps the explicit checked transfer",
        &[633],
        || {
            let l = demo(&["app/greet.js"]);
            let r = l
                .phase("work", &["--prove", "greeting", "--adaptive"])
                .ok_json();
            assert!(r["planJob"].is_null());
            assert_eq!(r["skippedReview"], true);
            assert_eq!(l.calls(), ["author"]);
            assert_eq!(l.checks(), 2);
            assert_eq!(l.read("app/greet.js"), GREET);
            let id = r["key"].as_str().unwrap();
            l.phase("work", &["--prove", "greeting", "--resume", id, "--commit"])
                .fail();
            l.phase(
                "work",
                &[
                    "--prove",
                    "greeting",
                    "--adaptive",
                    "--resume",
                    id,
                    "--commit",
                ],
            )
            .ok();
            assert_eq!(l.calls(), ["author"]);
            assert_eq!(l.read("app/greet.js"), PATCHED);
            assert_eq!(l.checks(), 3);
            let rep = l.cli(&["project", "report", id]).ok_json();
            assert_eq!(rep["modelCalls"], 1);
            assert!(rep["roles"]["plan"].is_null());
            l.clean();
        },
    );
    scenario(
        "The lead can request review and a wider fast path always includes it",
        &[634],
        || {
            for explicit in [true, false] {
                let files = if explicit {
                    vec!["app/greet.js"]
                } else {
                    vec!["app/greet.js", "app/other.js"]
                };
                let l = demo(&files);
                let mut flags = vec!["--adaptive", "--prove", "greeting"];
                if explicit {
                    flags.push("--review");
                }
                let r = l.phase("work", &flags).ok_json();
                assert_eq!(r["review"]["approved"], true);
                assert_eq!(l.calls(), ["author", "review"]);
                assert!(r["planJob"].is_null());
                l.clean();
            }
        },
    );
    scenario(
        "A broad, sensitive or oversized profile still requires a planner and independent review",
        &[635],
        || {
            for (paths, big) in [
                (
                    vec!["app/greet.js", "app/other.js", "app/more.js", "app/one.js"],
                    false,
                ),
                (vec!["app/greet.js", "app/security.js"], false),
                (vec!["app/greet.js", "app/other.js"], true),
            ] {
                let l = demo(&paths);
                if big {
                    l.write("app/other.js", "x".repeat(17000));
                    l.commit();
                }
                let r = l
                    .phase("work", &["--adaptive", "--prove", "greeting"])
                    .ok_json();
                assert_eq!(r["review"]["approved"], true);
                assert_eq!(l.calls(), ["scope", "author", "review"]);
                assert!(!l.prompt("author", 0).contains("UNUSED_OTHER_MARKER"));
                assert!(!l.prompt("review", 0).contains("UNUSED_OTHER_MARKER"));
                l.clean();
            }
        },
    );
    scenario(
        "An explicit request for a new test cannot be optimized into an unchecked author call",
        &[636],
        || {
            let l = demo(&["app/greet.js"]);
            l.write("tests/keep", "tracked");
            l.commit();
            l.replies("scope",&[json!({"steps":["fix"],"files":["app/greet.js"],"create":[],"risk":false,"test":"pure check"})]);
            let r = l
                .phase(
                    "work",
                    &[
                        "--adaptive",
                        "--prove",
                        "greeting",
                        "--test-file",
                        "tests/more.rs",
                    ],
                )
                .ok_json();
            assert_eq!(r["phase"], "approval");
            assert_eq!(l.calls(), ["scope"]);
            assert_eq!(l.checks(), 0);
            l.clean();
        },
    );
}
