//! Only an explicitly advertised effort on the requested Codex model may reach turn/start.
use crate::lab::*;
use serde_json::json;
const MODEL: &str = "gpt-6.3-astra";
pub fn run() {
    scenario("A real gateway run submits exactly the requested Persistent effort and refuses it for Claude",&[639],||{
 let l=Lab::gateway();
 l.write("role.json",json!({"mode":"expert","kind":"text","model":MODEL}).to_string());
 l.write("p.txt","one answer");
 for (key,provider,model) in [("yes","codex",MODEL),("bad","claude","opus")]{
 let mut cmd=l.gw(&["run","--context",".","--key",key,"--role",l.path("role.json").to_str().unwrap(),"--prompt",l.path("p.txt").to_str().unwrap(),"--provider",provider,"--model",model,"--effort","persistent","--wait-sec","15"]);
 let out=l.launch(&mut cmd,&[]);
 if provider=="codex"{
 let v=out.ok_json();
 assert_eq!(v["status"],"succeeded");
 assert_eq!(l.capture(key,"turn.json")["effort"],"persistent");
 assert_eq!(l.capture(key,"opened.json")["sandbox"],"read-only");
 assert!(l.job(key).join("listed.json").exists());
 }else{
 out.fail();
 assert!(!l.job(key).join("job.json").exists());
 }
 }
 });
    scenario("A missing effort, a different active model, or another model advertising Persistent cannot buy a turn",&[640],||{
 let l=Lab::gateway();
 let req=json!({"role":{"kind":"text","model":MODEL,"effort":"persistent","timeoutMin":0.5},"prompt":"question","images":[]});
 for (key,dialog) in [("limited",json!({"noPersistent":true})),("wrong",json!({"reroute":"other"})),("blank",json!({"reroute":""}))]{
 let reply=l.codex(key,&req,dialog);
 assert_eq!(reply["status"],"failed","{reply}");
 assert!(!l.job(key).join("turn.json").exists());
 }
 let job=l.codex("pages",&req,json!({"paged":true}));
 assert_eq!(job["status"],"succeeded","{job}");
 assert_eq!(l.capture("pages","listed.json")["cursor"],"next");
 assert_eq!(l.capture("pages","turn.json")["effort"],"persistent");
 });
}
