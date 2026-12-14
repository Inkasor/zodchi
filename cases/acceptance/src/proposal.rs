//! Exercise the planner protocol with a separate gateway process.
use crate::lab::*;
use serde_json::{json, Value};

fn ask(l: &Lab, reply: Value, tag: &str, requested: bool) -> Value {
    let private = l.dir.join(tag);
    std::fs::create_dir(&private).unwrap();
    let roles = l.dir.join("roles.json");
    let gateway = std::env::current_exe().unwrap();
    let test = if requested {
        json!({"test":{"path":"tests/boundary.rs","check":"quota","create":true,"source":null}})
    } else {
        json!({})
    };
    let args = json!(["scope",l.repo,{"files":["app/greet.js"],"checks":[]},"goal","job",private,
        {"provider":"claude","model":"opus","effort":"high"},test]);
    l.replies("scope", &[reply]);
    let answer = l.api_env(
        "project-expert",
        "expert",
        args,
        &[
            ("Z3_GATEWAY", gateway.to_str().unwrap()),
            ("ZODCHI_ROLES", roles.to_str().unwrap()),
            ("CLIENT_SANDBOX", l.dir.to_str().unwrap()),
        ],
    );
    assert_eq!(std::fs::read_dir(private).unwrap().count(), 0);
    answer
}
pub fn run() {
    scenario("Only an explicit test request gives the planner a test output, never a command or a second path",&[617],||{
    let l=Lab::greeting("valid");
    let mut plan=json!({"steps":["fix"],"files":["app/greet.js"],"risk":false,"create":[]});
    let code="pub fn check_boundary(){assert_eq!(quota(3,3),false);}\n";
    let mut with=plan.clone();
    with["test"]=json!(code);
    let ordinary=Lab::greeting("greeting");
    ordinary.replies("scope", std::slice::from_ref(&with));
    let refused=ordinary.phase("work",&["--prove","greeting","--stop-after","plan"]);
    refused.fail();
    assert!(refused.stderr.contains("schema"),"{}",refused.stderr);
    assert_eq!(ordinary.calls(),["scope"]);
    ordinary.clean();
    let result=ask(&l,with.clone(),"new",true);
    assert_eq!(result["value"],with,"{result}");
    let prompt=l.prompt("scope",0);
    assert!(prompt.contains("tests/boundary.rs")&&prompt.contains("quota")&&prompt.contains("\"test\""));
    assert!(!prompt.contains("Never edit tests."));
    assert!(ask(&l,with.clone(),"regular",false)["error"].is_string());
    assert!(ask(&l,plan.clone(),"missing",true)["error"].is_string());
    for (i,v) in [json!(" "),json!("bad\u{0}"),json!({"argv":["node"]}),json!("я".repeat(17_000))].into_iter().enumerate(){
        plan["test"]=v;
        assert!(ask(&l,plan.clone(),&format!("invalid-{i}"),true)["error"].is_string());
    }
    with["path"]=json!("other.js");
    assert!(ask(&l,with,"escape",true)["error"].is_string());
    l.clean();
 });
}
