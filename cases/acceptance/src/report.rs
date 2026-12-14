use crate::history::{fixture, session, store};
use crate::lab::*;
use serde_json::{json, Value};

fn open(l: &Lab, reference: &str) -> Value {
    let output = l.cli(&["project", "report", reference]);
    let data = output.ok_json();
    for text in [
        "PRIVATE_SAMPLE",
        reference,
        &l.dir.to_string_lossy(),
        "profile.json",
        &"a".repeat(40),
    ] {
        assert!(!output.stdout.contains(text) && !output.stderr.contains(text));
    }
    assert_eq!(data["reportVersion"], 1);
    assert_eq!(data["readerVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(data["scope"], "saved-snapshot");
    data
}
fn sample(l: &Lab, selection: Value, usage: Value) -> String {
    session(
        &store(l),
        json!({"plan":{"steps":["PRIVATE_SAMPLE"]},
       "write":{"receipt":{"usage":usage,"checks":[{"name":"PRIVATE_SAMPLE","code":0}]}},
       "skippedReview":true}),
        json!({"work":{"prove":"check"},"roles":{"write":selection}}),
        true,
    )
}
fn direct(l: &Lab, id: &str, value: Value) {
    l.write(&format!(".git/zodchi-project/{id}.json"), value.to_string());
}
const ID: &str = "mabc91-aedfe495-eb99-4322-9698-a248ff4c2b05";
pub fn run() {
    scenario(
        "Report counts Codex cached input once across three roles",
        &[592],
        || {
            let l = fixture();
            let role = json!({"provider":"codex","model":"gpt-6.3-astra","effort":"medium"});
            let key = session(
                &store(&l),
                json!({
                   "planJob":{"usage":{"inputTokens":6138,"cachedInputTokens":0,"outputTokens":385,"ms":11390}},
                   "write":{"receipt":{"checks":[{"name":"PRIVATE_SAMPLE","code":0}],"usage":{"inputTokens":6489,"cachedInputTokens":2560,"outputTokens":635,"ms":15870}}},
                   "reviewJob":{"usage":{"inputTokens":7255,"cachedInputTokens":0,"outputTokens":48,"ms":4680}},
                   "review":{"approved":true,"findings":["PRIVATE_SAMPLE"]}
                }),
                json!({"roles":{"plan":role,"write":role,"review":role}}),
                true,
            );
            let result = open(&l, &key);
            assert_eq!(result["mode"], "staged");
            assert_eq!(result["review"], "approved");
            assert_eq!(result["roles"]["write"]["uncachedInputTokens"], 3929);
            assert_eq!(result["roles"]["write"]["model"], "gpt-6.3-astra");
            assert_eq!(
                result["totals"],
                json!({"inputTokens":19882,"cachedInputTokens":2560,"uncachedInputTokens":17322,"outputTokens":1068,"cacheHitPercent":12.88,"modelMs":31940})
            );
            assert_eq!(result["checks"], json!({"passed":1,"total":1}));
            assert_eq!(result, open(&l, &key[..8]));
        },
    );
    scenario(
        "Claude billable input includes reads and cache writes",
        &[593],
        || {
            let l = fixture();
            direct(
                &l,
                ID,
                json!({"key":ID,"mode":"run","model":"claude|sonnet|medium","ok":true,
            "usage":{"inputTokens":2,"cachedInputTokens":6890,"cacheCreationInputTokens":520,"outputTokens":916,"ms":12031}}),
            );
            let history = l.cli(&["project", "history"]).ok_json();
            assert_eq!(history["receipts"]["items"][0]["key"], ID);
            let result = open(&l, ID);
            let row = &result["roles"]["write"];
            assert_eq!(row["provider"], "claude");
            assert_eq!(row["effort"], "medium");
            assert_eq!(row["cacheCreationInputTokens"], 520);
            assert_eq!(row["inputTokens"], 7412);
            assert_eq!(row["uncachedInputTokens"], 522);
            assert_eq!(result["totals"]["inputTokens"], 7412);
            assert_eq!(result["totals"]["cachedInputTokens"], 6890);
        },
    );
    scenario(
        "Missing role usage cannot silently reduce totals",
        &[594],
        || {
            let l = fixture();
            let key = sample(
                &l,
                json!({"provider":"codex","model":"gpt-6.1-terra","effort":"low"}),
                json!({"inputTokens":100,"cachedInputTokens":0,"outputTokens":5}),
            );
            let data = open(&l, &key);
            assert_eq!(data["review"], "skipped");
            assert!(data["roles"].get("review").is_none());
            assert!(data["roles"]["plan"]["inputTokens"].is_null());
            assert_eq!(data["roles"]["write"]["inputTokens"], 100);
            assert!(data["totals"]["inputTokens"].is_null());
        },
    );
    scenario(
        "Report drops unexpected fields even with a correct checksum",
        &[595],
        || {
            let l = fixture();
            let key = sample(
                &l,
                json!({"provider":"PRIVATE_SAMPLE","model":"gpt-PRIVATE_SAMPLE","effort":"PRIVATE_SAMPLE"}),
                json!({"inputTokens":42,"cachedInputTokens":1,"PRIVATE_SAMPLE":123,"ms":"PRIVATE_SAMPLE"}),
            );
            let data = open(&l, &key);
            assert!(data["roles"]["write"]["model"].is_null());
            assert!(data["roles"]["write"]["inputTokens"].is_null());
            assert!(data["roles"]["write"]["modelMs"].is_null());
        },
    );
    scenario(
        "Invalid counters and zero denominators stay unknown",
        &[596],
        || {
            let l = fixture();
            for usage in [
                json!({"inputTokens":0,"cachedInputTokens":0}),
                json!({"inputTokens":25,"cachedInputTokens":26}),
                json!({"inputTokens":-3,"cachedInputTokens":1}),
                json!({"inputTokens":0.1,"cachedInputTokens":0}),
                json!({"inputTokens":12,"cachedInputTokens":"1"}),
            ] {
                direct(
                    &l,
                    ID,
                    json!({"key":ID,"mode":"run","model":"codex|gpt-6.3-astra|medium","ok":true,"usage":usage}),
                );
                let data = open(&l, ID);
                assert!(data["totals"]["cacheHitPercent"].is_null());
                assert!(data["roles"]["write"]["cacheHitPercent"].is_null());
            }
        },
    );
    scenario(
        "Unknown IDs, traversal, extra flags and broken state fail closed",
        &[597],
        || {
            let l = fixture();
            let key = sample(&l, json!({}), Value::Null);
            put(
                store(&l).join(format!("state-{key}/state.json")),
                r#"{"goal":"PRIVATE_SAMPLE"}"#,
            );
            for args in [
                vec![],
                vec![key.as_str()],
                vec!["../PRIVATE_SAMPLE"],
                vec![ID],
                vec![ID, "--patch"],
                vec!["--patch"],
            ] {
                let out = l.cli(&[&["project", "report"][..], &args].concat());
                out.fail();
                assert!(out.stdout.is_empty());
                assert!(
                    !out.stderr.contains("PRIVATE_SAMPLE")
                        && !out.stderr.contains(&*l.dir.to_string_lossy())
                );
            }
        },
    );
    scenario(
        "A local check has no model role and exports no commands",
        &[598],
        || {
            let l = fixture();
            direct(
                &l,
                ID,
                json!({"key":ID,"mode":"check","ok":false,"checks":[{"code":1,"name":"PRIVATE_SAMPLE"}],"command":"PRIVATE_SAMPLE"}),
            );
            let data = open(&l, ID);
            assert_eq!(data["roles"], json!({}));
            assert_eq!(data["checks"], json!({"total":1,"passed":0}));
            assert!(data["totals"]["inputTokens"].is_null());
        },
    );
    scenario(
        "Report rejects linked receipts and substituted keys",
        &[599],
        || {
            let l = fixture();
            let file = l.path(&format!(".git/zodchi-project/{ID}.json"));
            direct(&l, ID, json!({"key":"PRIVATE_SAMPLE","mode":"apply"}));
            let history = l.cli(&["project", "history"]).ok_json();
            assert!(history["receipts"]["items"][0].get("key").is_none());
            l.cli(&["project", "report", ID]).fail();
            direct(&l, ID, json!({"key":ID,"mode":"apply"}));
            std::fs::hard_link(&file, l.dir.join("linked.json")).unwrap();
            l.cli(&["project", "report", ID]).fail();
        },
    );
    scenario(
        "A real work package can be reported offline without a new call",
        &[600],
        || {
            let l = Lab::greeting("greeting");
            let work = l.phase("work", &["--prove", "greeting"]).ok_json();
            let ref_id = work["key"].as_str().unwrap();
            let before = l.checks();
            let calls = l.calls();
            let latest = open(&l, ref_id);
            assert_eq!(latest["mode"], "work");
            assert_eq!(latest["roles"]["write"]["provider"], "claude");
            assert_eq!(latest["review"], "skipped");
            assert_eq!(l.checks(), before);
            assert_eq!(l.calls(), calls);
            l.clean();
        },
    );
}
