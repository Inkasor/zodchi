//! Cross the approval boundary through the real CLI. The repository supplies a trusted
//! probe, with a recognizable test body as input. Nothing below executes model code.
use crate::lab::*;
use serde_json::json;
const TEST: &str = "checks/boundary.rs";
const MARK: &str = "pub fn check_boundary() { assert_eq!(greeting(), \"hi\"); }\n";
fn goal(l: &Lab, path: &str, more: &[&str]) -> Out {
    l.phase(
        "work",
        &[&["--test-file", path, "--prove", "greeting"][..], more].concat(),
    )
}
fn setup(mode: &str, append: bool) -> Lab {
    let l = Lab::greeting(mode);
    l.write("checks/keep.txt", "unrelated");
    if append {
        l.write(TEST, "// existing\n");
    }
    l.commit();
    l.replies(
        "scope",
        &[json!({"steps":["greet"],"files":["app/greet.js"],"create":[],"risk":false,"test":MARK})],
    );
    l
}
pub fn run() {
    scenario("The proposed test is visible before execution, immutable through a correction and transferred with the checked patch",&[625],||{
 let l=setup("planned",false);
 let before=l.head();
 let plan=goal(&l,TEST,&[]).ok_json();
 assert_eq!(plan["phase"],"approval");
 assert_eq!(plan["test"]["code"],MARK);
 assert_eq!(plan["test"]["path"],TEST);
 assert_eq!(plan["test"]["approved"],false);
 let digest=plan["test"]["sha256"].as_str().unwrap();
 assert_eq!(digest.len(),64);
 let id=plan["key"].as_str().unwrap();
 let history=l.cli(&["project","history",id]);
 let summary=history.ok_json();
 assert!(!history.stdout.contains("check_boundary"));
 assert_eq!(summary["session"]["nextAction"],"approve-test");
 assert_eq!(summary["session"]["test"]["sha256"],digest);
 assert_eq!(goal(&l,TEST,&["--resume",id]).ok_json()["test"],plan["test"]);
 goal(&l,TEST,&["--resume",id,"--approve-test",&"0".repeat(64)]).fail();
 goal(&l,TEST,&["--resume",id,"--commit"]).fail();
 goal(&l,"checks/changed.rs",&["--resume",id,"--approve-test",digest]).fail();
 assert_eq!(l.calls(),["scope"]);
 assert_eq!(l.checks(),0);
 assert!(!l.repo.join(TEST).exists());
 l.replies("author",&[json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'try'"}]}),
 json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'hi'"}]})]);
 let output=goal(&l,TEST,&["--resume",id,"--approve-test",digest]).ok_json();
 assert_eq!(output["test"]["approved"],true);
 assert_eq!(output["test"]["sha256"],digest);
 assert_eq!(output["baseline"]["kind"],"red");
 assert_eq!(output["attempts"],2);
 assert_eq!(output["skippedReview"],true);
 assert_eq!(l.calls(),["scope","author","author"]);
 assert_eq!(l.checks(),4);
 assert_eq!(l.head(),before);
 assert!(!l.repo.join(TEST).exists());
 let details=l.cli(&["project","history",id,"--patch"]).ok_json();
 assert_eq!(details["test"]["code"],MARK);
 assert_eq!(details["test"]["sha256"],digest);
 assert_eq!(details["patch"]["edits"][0]["file"],"app/greet.js");
 assert!(l.prompt("author",0).contains("check_boundary"));
 l.clean();
 let committed=goal(&l,TEST,&["--resume",id,"--commit"]).ok_json();
 assert_eq!(l.head(),committed["commit"]);
 assert_eq!(l.git(&["rev-parse","HEAD^"]),before);
 assert_eq!(l.read(TEST),MARK);
 assert_eq!(l.read("app/greet.js"),PATCHED);
 assert_eq!(l.calls(),["scope","author","author"]);
 assert_eq!(l.checks(),5);
 l.clean();
 });
    scenario("Append-only tests preserve previous assertions, explicit review sees the new test before landing",&[626],||{
 let l=setup("planned",true);
 let plan=goal(&l,TEST,&["--review","--stop-after","plan"]).ok_json();
 let id=plan["key"].as_str().unwrap();
 let digest=plan["test"]["sha256"].as_str().unwrap();
 assert_eq!(plan["test"]["create"],false);
 assert_eq!(l.checks(),0);
 assert!(l.prompt("scope",0).contains("// existing"));
 let r=goal(&l,TEST,&["--review","--resume",id,"--approve-test",digest]).ok_json();
 assert_eq!(r["review"]["approved"],true);
 assert_eq!(l.calls(),["scope","author","review"]);
 assert!(l.prompt("review",0).contains("check_boundary"));
 assert_eq!(l.read(TEST),"// existing\n");
 goal(&l,TEST,&["--review","--resume",id,"--commit"]).ok();
 assert!(l.read(TEST).starts_with("// existing\n"));
 assert!(l.read(TEST).ends_with(MARK));
 l.clean();
 });
    scenario("A missing runner, unchanged passing tests or pre-existing failure cannot justify paying the writer",&[627],||{
 for mode in ["valid","greeting","alter-test"]{
 let l=setup(mode,false);
 let p=goal(&l,TEST,&[]).ok_json();
 let id=p["key"].as_str().unwrap();
 let digest=p["test"]["sha256"].as_str().unwrap();
 goal(&l,TEST,&["--resume",id,"--approve-test",digest]).fail();
 assert_eq!(l.calls(),["scope"]);
 assert!(!l.repo.join(TEST).exists());
 l.clean();
 }
 });
    scenario(
        "Unsafe paths, ignored files and writer targets cannot be used as proposed tests",
        &[628],
        || {
            let l = setup("planned", false);
            l.write(".gitignore", "checks/ignored.rs\n");
            l.write("checks/edit.rs", "must remain outside writer");
            l.write(PROFILE,json!({"version":1,"name":"work","files":["app/greet.js","checks/edit.rs"],"create":["checks/new.rs"],"checks":[l.probe("greeting","planned")]}).to_string());
            l.commit();
            for path in [
                "checks/edit.rs",
                "checks/ignored.rs",
                "checks/new.rs",
                "checks/New.rs",
                "checks/missing/a.rs",
                "checks/.env",
            ] {
                goal(&l, path, &[]).fail();
            }
            assert!(l.calls().is_empty());
            assert_eq!(l.checks(), 0);
            l.clean();
        },
    );
}
