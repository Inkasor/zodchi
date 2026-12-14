//! The release budget must hold on both warm passes, regardless of which pass was fastest.
use crate::lab::*;
use serde_json::{json, Value};
pub fn run() {
    scenario("A quick first check cannot hide a slow warm pass, and a cold first pass is not a warm failure", &[647],||{
 let l=Lab::new();let root=source();
 let frames=json_file(root.join("config/frames.json"))["frames"].clone();
 let baseline=json_file(root.join("config/baseline.json"));
 for (runs,legacy,expected,worst) in [
 (json!([1779,482,569]),482,0,569),
 (json!([1904,1000,491]),491,0,1000),
 (json!([53,1001,490]),53,1,1001),
 (json!([281,350,1001]),281,1,1001),
 (json!([800,1001,1000]),800,1,1001),
 (json!([120,300]),120,2,0),
 (json!([120,null,300]),120,2,0),
 (json!([120,300,-1]),120,2,0)
 ]{
 let mut measured=baseline.clone();measured["edit_build_ms"]=json!(4300);measured["hot_check_ms"]=json!(legacy);
 measured["hot_check_runs"]=runs;
 let input=json!({"frames":frames,"baseline":baseline,"measured":measured,"row":{"baseline":true}});
 let mut c=l.product("node");
 c.arg(root.join("scripts/gate.mjs")).arg("--evaluate").env("PATH",l.minimal_path());
 let out=l.launch(&mut c,input.to_string().as_bytes());
 let obj: Value=serde_json::from_str(&out.stdout).unwrap();
 assert_eq!(out.code,expected,"{input}: {obj}");
 if expected==1 { assert_eq!(obj["breaches"][0]["frame"],"hot_check_ms");assert_eq!(obj["breaches"][0]["actual"],worst);}
 }
 });
}
