//! A tracked scenario cannot become the author's solution, even in a broad profile.
use crate::lab::*;
use serde_json::json;
pub fn run() {
    scenario(
        "The cases directory is as immutable as tests and checks in work profiles",
        &[646],
        || {
            let l = Lab::greeting("greeting");
            let path = "cases/acceptance/src/proof.rs";
            l.write(path, "// reference\n");
            l.write(PROFILE,json!({"name":"greeting","version":1,"files":["app/greet.js",path],"checks":[l.probe("greeting","greeting")]}).to_string());
            l.commit();
            l.replies(
                "scope",
                &[json!({"steps":["fix"],"files":["app/greet.js",path],"create":[],"risk":false})],
            );
            let result = l.phase("work", &["--prove", "greeting"]);
            result.fail();
            assert!(
                result.stderr.contains("frozen plan scope"),
                "{}",
                result.stderr
            );
            assert_eq!(l.calls(), ["scope"]);
            assert_eq!(l.read(path).trim(), "// reference");
            assert_eq!(l.read("app/greet.js"), GREET);
            l.clean();
        },
    );
}
