//! The public report must account for work that did not produce the final patch.
use crate::history::{fixture, session, store};
use crate::lab::*;
use serde_json::{json, Value};
fn read_report(l: &Lab, id: &str) -> Value {
    let proc = l.cli(&["project", "report", id]);
    let v = proc.ok_json();
    for name in [id, "PRIVATE_MARK", l.dir.to_str().unwrap(), "profile.json"] {
        assert!(!proc.stdout.contains(name) && !proc.stderr.contains(name));
    }
    v
}
pub fn run() {
    scenario(
        "A paid attempt, its correction and the final local transfer have distinct counters",
        &[620],
        || {
            let l = fixture();
            let role = json!({"provider":"claude","model":"sonnet","effort":"medium"});
            let selection = json!({"roles":{"plan":{"provider":"codex","model":"gpt-6.3-astra","effort":"high"},"write":role},"work":{"prove":"quota"}});
            let write = json!({"inputTokens":20,"cachedInputTokens":60,"cacheCreationInputTokens":20,"outputTokens":12,"ms":900});
            let timing = json!({"prepareMs":9,"checksMs":34,"cleanupMs":7,"elapsedMs":1080,"dependenciesMs":null,"PRIVATE_MARK":1});
            let data = json!({"skippedReview":true,"commit":"a".repeat(40),"write":{"receipt":{"usage":write,"checks":[{"name":"PRIVATE_MARK","code":0}]}},
            "events":[
            {"kind":"baseline","called":false,"ok":false,"timing":timing},
            {"kind":"plan","called":true,"ok":true,"usage":{"inputTokens":1000,"cachedInputTokens":700,"outputTokens":15,"ms":500}},
            {"kind":"write","called":true,"ok":false,"usage":write,"timing":timing,"failure":"checks","PRIVATE_MARK":1},
            {"kind":"write","called":true,"ok":true,"usage":write,"timing":timing},
            {"kind":"apply","called":false,"ok":true,"timing":timing}
            ]});
            let id = session(&store(&l), data, selection, true);
            let r = read_report(&l, &id);
            assert_eq!(r["attempts"], 2, "{r}");
            assert_eq!(r["modelCalls"], 3);
            assert_eq!(r["accepted"], true);
            assert_eq!(r["transferred"], true);
            assert_eq!(r["roles"]["write"]["inputTokens"], 200);
            assert_eq!(r["roles"]["write"]["cacheCreationInputTokens"], 40);
            assert_eq!(r["totals"]["inputTokens"], 1200);
            assert_eq!(r["totals"]["cachedInputTokens"], 820);
            assert_eq!(r["totals"]["uncachedInputTokens"], 380);
            assert_eq!(r["totals"]["modelMs"], 2300);
            assert_eq!(r["totals"]["outputTokens"], 39);
            assert_eq!(r["timing"]["prepareMs"], 36);
            assert_eq!(r["timing"]["checksMs"], 136);
            assert_eq!(r["timing"]["cleanupMs"], 28);
            assert_eq!(r["events"][2]["kind"], "write");
            assert_eq!(r["events"][2]["ok"], false);
            assert_eq!(r["events"][4]["kind"], "apply");
            assert_eq!(r["events"][4]["called"], false);
            assert!(r["events"][4]["usage"].is_null());
        },
    );
    scenario(
        "Missing token or call data stays unknown. Applying a prepared patch never calls a model",
        &[621],
        || {
            let l = fixture();
            let id = session(
                &store(&l),
                json!({"events":[{"kind":"write","called":null,"ok":false,"failure":"PRIVATE_MARK","timing":null}]}),
                json!({"work":{"prove":"quota"}}),
                true,
            );
            let r = read_report(&l, &id);
            assert_eq!(r["attempts"], 1);
            assert_eq!(r["accepted"], false);
            assert!(
                r["modelCalls"].is_null()
                    && r["totals"]["inputTokens"].is_null()
                    && r["timing"]["checksMs"].is_null()
            );
            let name = "mabc91-aedfe495-eb99-4322-9698-a248ff4c2b05";
            l.write(&format!(".git/zodchi-project/{name}.json"),json!({"key":name,"mode":"apply","timing":{"prepareMs":6,"checksMs":8,"cleanupMs":4},"checks":[{"code":0}],"ok":true,"commit":null}).to_string());
            let ready = read_report(&l, name);
            assert_eq!(ready["attempts"], 0);
            assert_eq!(ready["modelCalls"], 0);
            assert_eq!(ready["accepted"], true);
            assert_eq!(ready["transferred"], false);
            assert_eq!(ready["timing"]["checksMs"], 8);
            assert_eq!(ready["events"][0]["kind"], "apply");
        },
    );
}
