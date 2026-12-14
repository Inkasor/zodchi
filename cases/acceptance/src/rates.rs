//! A reference API estimate per call cannot be read as subscription usage.
use crate::history::{fixture, session, store};
use crate::lab::*;
use serde_json::{json, Value};
fn report(l: &Lab, roles: Value, events: Value) -> Value {
    let key = session(
        &store(l),
        json!({"events":events}),
        json!({"work":{"prove":"greeting"},"roles":roles}),
        true,
    );
    l.cli(&["project", "report", &key]).ok_json()
}
fn eq(v: &Value, expected: f64) {
    assert!(
        (v.as_f64().unwrap() - expected).abs() < 0.000000001,
        "{v} expected {expected}"
    );
}
pub fn run() {
    scenario("Standard API estimate charges cache reads and writes once, retries at the rate of each individual call",&[629],||{
 let l=fixture();
 let roles=json!({"plan":{"provider":"codex","model":"gpt-6.3-astra","effort":"high"},"write":{"provider":"claude","model":"sonnet","effort":"medium"}});
 let rows=json!([
 {"kind":"baseline","called":false,"ok":false,"ms":6},
 {"kind":"plan","called":true,"ms":400,"usage":{"inputTokens":1000,"cachedInputTokens":600,"cacheCreationInputTokens":100,"outputTokens":10}},
 {"kind":"write","called":true,"ms":90,"usage":{"inputTokens":100,"cachedInputTokens":500,"cacheCreationInputTokens":200,"outputTokens":15}},
 {"kind":"write","called":true,"ms":120,"usage":{"inputTokens":60,"cachedInputTokens":300,"cacheCreationInputTokens":100,"outputTokens":10}},
 {"kind":"apply","called":false,"ok":true,"ms":22}]);
 let r=report(&l,roles,rows);
 assert_eq!(r["modelCalls"],3);
 assert_eq!(r["repeatCalls"],1,"{r}");
 assert_eq!(r["activeMs"],638);
 let e=&r["estimate"];
 assert_eq!(e["currency"],"USD");
 assert_eq!(e["basis"],"standard-api-2026-12-14");
 eq(&e["roles"]["plan"],0.00404);
 eq(&e["roles"]["write"],0.00140);
 eq(&e["total"],0.00544);
 });
    scenario("Long context is per request. Unknown prices and missing cache counters cannot lower totals",&[630],||{
 let l=fixture();
 let model=json!({"write":{"provider":"codex","model":"gpt-6.1-terra","effort":"medium"}});
 let call=json!({"kind":"write","called":true,"ms":4,"usage":{"inputTokens":300000,"cachedInputTokens":100000,"cacheCreationInputTokens":0,"outputTokens":10}});
 let small=json!({"kind":"write","called":true,"ms":3,"usage":{"inputTokens":1000,"cachedInputTokens":0,"cacheCreationInputTokens":0,"outputTokens":10}});
 let r=report(&l,model.clone(),json!([call,small]));
 eq(&r["estimate"]["total"],0.411125);
 let unknown=report(&l,json!({"write":{"provider":"codex","model":"private"}}),json!([small]));
 assert!(unknown["estimate"]["total"].is_null());
 let mut bad=small.clone();
 bad["usage"]["cacheCreationInputTokens"]=Value::Null;
 assert!(report(&l,model.clone(),json!([bad,small]))["estimate"]["total"].is_null());
 bad["usage"]["cacheCreationInputTokens"]=json!(2000);
 assert!(report(&l,model,json!([bad]))["estimate"]["total"].is_null());
 let local=report(&l,json!({}),json!([{"kind":"apply","called":false,"ms":5}]));
 eq(&local["estimate"]["total"],0.0);
 assert_eq!(local["modelCalls"],0);
 });
}
