use crate::lab::*;
use serde_json::{json, Value};

const ID: &str = "00000000-0000-4000-8000-000000000000";
fn parse(l: &Lab, flags: Vec<&str>) -> Value {
    let mut args = vec!["PROFILE", "GOAL"];
    args.extend(flags);
    l.api("project-work", "parseWork", json!([args]))
}

pub fn run() {
    scenario(
        "A proposed test requires a named check and approval stays outside session identity",
        &[618],
        || {
            let l = Lab::greeting("greeting");
            let result = l.phase(
                "work",
                &["--manual", "--prove", "greeting", "--stop-after", "plan"],
            );
            result.ok();
            assert_eq!(
                serde_json::from_str::<Value>(&result.stdout).unwrap()["phase"],
                "plan"
            );
            assert_eq!(l.calls(), ["scope"]);
            l.clean();
            let mut args = vec!["--test-file", "tests/Квота 2.rs", "--prove", "quota"];
            let request = parse(&l, args.clone());
            assert_eq!(
                request["value"]["work"],
                json!({"testFile":"tests/Квота 2.rs","prove":"quota","review":false,"regression":false})
            );
            assert!(request["value"]["approval"].is_null());
            let digest = "d".repeat(64);
            args.extend(["--resume", ID, "--approve-test", &digest]);
            let resume = parse(&l, args);
            assert_eq!(resume["value"]["work"], request["value"]["work"]);
            assert_eq!(resume["value"]["approval"], digest);
            assert_eq!(
                resume["value"]["args"],
                json!(["PROFILE", "GOAL", "--resume", ID])
            );
            let manual = parse(&l, vec!["--manual", "--prove", "quota"]);
            assert_eq!(manual["value"]["work"]["manual"], true);
            let ordinary = parse(&l, vec!["--prove", "quota"]);
            assert_eq!(
                ordinary["value"],
                json!({"args":["PROFILE","GOAL"],"work":{"prove":"quota","regression":false,"review":false}})
            );
        },
    );
    scenario(
        "Test approval cannot alter the goal, introduce a shell, or transfer a patch in one action",
        &[619],
        || {
            let l = Lab::greeting("valid");
            let sha = "b".repeat(64);
            let path = "tests/quota.rs";
            for bad in [
                vec!["--approve-test", &sha, "--resume", ID, "--prove", "quota"],
                vec!["--test-file", path, "--regression"],
                vec!["--test-file", path, "--manual", "--prove", "quota"],
                vec![
                    "--test-file",
                    path,
                    "--prove",
                    "quota",
                    "--approve-test",
                    &sha,
                ],
                vec![
                    "--test-file",
                    path,
                    "--prove",
                    "quota",
                    "--resume",
                    ID,
                    "--approve-test",
                    "tiny",
                ],
                vec![
                    "--test-file",
                    path,
                    "--prove",
                    "quota",
                    "--resume",
                    ID,
                    "--approve-test",
                    &sha,
                    "--commit",
                ],
                vec![
                    "--test-file",
                    path,
                    "--prove",
                    "quota",
                    "--resume",
                    ID,
                    "--approve-test",
                    &sha,
                    "--stop-after",
                    "plan",
                ],
                vec!["--test-file", path, "--test-file", path, "--prove", "quota"],
                vec!["--test-file", "../tests/a.rs", "--prove", "quota"],
                vec!["--test-file", "src/code.js", "--prove", "quota"],
                vec!["--test-file", "tests/x;bad.rs", "--prove", "quota"],
            ] {
                let out = l.phase("work", &bad);
                out.fail();
                assert!(out.stderr.contains("usage project work"), "{}", out.stderr);
            }
            assert!(l.calls().is_empty());
            assert_eq!(l.checks(), 0);
            l.clean();
        },
    );
}
