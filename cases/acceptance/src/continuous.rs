//! Test project-level effort transport independent of native provider availability.
use crate::lab::*;
use serde_json::json;
pub fn run() {
    scenario("Codex persistent survives every text role and public report, without changing Max or Claude",&[637],||{
 let l=Lab::greeting("greeting");
 let mut cmd=l.project_cmd(&["work",PROFILE,l.dir.join("goal.txt").to_str().unwrap(),"--prove","greeting","--review"]);
 cmd.env("Z3_PROVIDER","codex").env("Z3_MODEL","gpt-6.3-astra").env("Z3_EFFORT","persistent");
 let info=l.launch(&mut cmd,&[]).ok_json();
 assert_eq!(l.calls(),["scope","author","review"]);
 let id=info["key"].as_str().unwrap();
 let report=l.cli(&["project","report",id]).ok_json();
 for (stage,call) in [("plan","scope"),("write","author"),("review","review")]{
 let args=json_file(l.dir.join(format!("{call}-0.json")));
 let pair=args.as_array().unwrap().windows(2).any(|pair|pair[0]=="--effort"&&pair[1]=="persistent");
 assert!(pair);
 assert_eq!(info["roles"][stage]["effort"],"persistent");
 assert_eq!(report["roles"][stage]["effort"],"persistent");
 }
 let mut invalid=l.project_cmd(&["preset"]);
 invalid.env("Z3_PROVIDER","claude").env("Z3_MODEL","opus").env("Z3_EFFORT","persistent");
 l.launch(&mut invalid,&[]).fail();
 let val=l.api("project-role","writer",json!([{"Z3_PROVIDER":"codex","Z3_MODEL":"gpt-6.3-astra","Z3_EFFORT":"max"}]));
 assert_eq!(val["value"]["effort"],"max");
 l.clean();
 });
}
