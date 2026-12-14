//! Lead agents can keep long conversations small without losing decisions, evidence or charges.
use crate::lab::*;
use serde_json::json;
pub fn run() {
    scenario(
        "Brief output is optional, can switch on resume and keeps the decision outside the writer",
        &[643],
        || {
            let l = Lab::greeting("greeting");
            l.phase("work", &["--prove", "greeting", "--brief", "--brief"])
                .fail();
            assert!(l.calls().is_empty());
            let concise = l.phase("work", &["--prove", "greeting", "--brief"]);
            let r = concise.ok_json();
            let id = r["key"].as_str().unwrap();
            assert_eq!(r["next"], "inspect");
            assert_eq!(r["changed"], json!(["app/greet.js"]));
            assert_eq!(r["checks"][0]["name"], "greeting");
            assert_eq!(r["checks"][0]["code"], 0);
            assert!(
                r.get("write").is_none() && r.get("roles").is_none() && r.get("plan").is_none()
            );
            assert_eq!(r["review"], "skipped");
            assert_eq!(r["attempts"], 1);
            assert_eq!(r["modelCalls"], 2);
            assert_eq!(l.read("app/greet.js"), GREET);
            let detail = l
                .phase("work", &["--resume", id, "--prove", "greeting"])
                .ok_json();
            assert_eq!(detail["write"]["ok"], true);
            assert!(
                concise.stdout.len() * 2 < detail.to_string().len(),
                "{}",
                concise.stdout
            );
            let report = l.cli(&["project", "report", id]).ok_json();
            assert_eq!(r["totals"], report["totals"]);
            assert_eq!(r["estimatedUsd"], report["estimate"]["total"]);
            let done = l
                .phase(
                    "work",
                    &["--resume", id, "--prove", "greeting", "--commit", "--brief"],
                )
                .ok_json();
            assert_eq!(done["next"], "done");
            assert_eq!(done["commit"], l.head());
            assert_eq!(done["modelCalls"], 2);
            assert_eq!(l.calls(), ["scope", "author"]);
            l.clean();
        },
    );
    scenario(
        "The short mode shows an unapproved test and nothing will execute before inspection",
        &[644],
        || {
            let l = Lab::greeting("planned");
            l.write("checks/keep.txt", "ok");
            l.commit();
            l.replies("scope",&[json!({"steps":["greet"],"files":["app/greet.js"],"create":[],"risk":false,"test":"// READ_THIS_CODE\n"})]);
            let pending = l
                .phase(
                    "work",
                    &[
                        "--brief",
                        "--test-file",
                        "checks/proof.rs",
                        "--prove",
                        "greeting",
                    ],
                )
                .ok_json();
            assert_eq!(pending["next"], "approve-test");
            assert_eq!(pending["test"]["code"], "// READ_THIS_CODE\n");
            assert_eq!(pending["test"]["approved"], false);
            let id = pending["key"].as_str().unwrap();
            let digest = pending["test"]["sha256"].as_str().unwrap();
            assert_eq!(digest.len(), 64);
            let r = l.cli(&["project", "report", id]).ok_json();
            assert_eq!(r["stage"], "approval");
            assert_eq!(r["accepted"], false);
            assert_eq!(r["modelCalls"], 1);
            assert_eq!(l.calls(), ["scope"]);
            assert_eq!(l.checks(), 0);
            l.clean();
        },
    );
    scenario(
        "Fresh staged sessions count each call once across resumes and keep the transfer free",
        &[645],
        || {
            let l = Lab::greeting("valid");
            let first = l.phase("staged", &["--stop-after", "plan"]).ok_json();
            let id = first["key"].as_str().unwrap();
            l.phase("staged", &["--resume", id, "--commit"]).ok();
            let r = l.cli(&["project", "report", id]).ok_json();
            assert_eq!(r["mode"], "staged");
            assert_eq!(r["modelCalls"], 3, "{r}");
            assert_eq!(r["attempts"], 1);
            assert_eq!(r["accepted"], true);
            assert_eq!(r["transferred"], true);
            assert_eq!(r["repeatCalls"], 0);
            assert!(r["timing"]["checksMs"].is_number() && r["activeMs"].is_number());
            let events = r["events"].as_array().unwrap();
            assert_eq!(
                events
                    .iter()
                    .map(|v| v["kind"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                ["plan", "write", "review", "apply"]
            );
            assert!(events.iter().all(|e| e["ms"].is_number()));
            l.clean();
        },
    );
}
