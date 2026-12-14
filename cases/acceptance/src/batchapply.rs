//! Multiple compatible inputs should cost one clone, check pass and optional single commit.
use crate::lab::*;
use serde_json::json;
fn input(l: &Lab, file: &str, name: &str, old: &str, new: &str) -> String {
    let target = l.dir.join(name);
    put(
        &target,
        json!({"edits":[{"file":file,"old":old,"new":new}]}).to_string(),
    );
    target.to_str().unwrap().to_owned()
}
pub fn run() {
    scenario(
        "Two disjoint ready patches share checks and a single atomic commit without a model",
        &[631],
        || {
            let l = Lab::greeting("greeting");
            let a = input(&l, "app/greet.js", "one.json", "'hello'", "'hi'");
            let b = input(
                &l,
                "app/other.js",
                "two.json",
                "UNUSED_OTHER_MARKER",
                "updated",
            );
            let args = ["apply", PROFILE, &a, "--with", &b];
            let before = l.head();
            let r = l.project(&args).ok_json();
            assert_eq!(r["parts"], 2);
            assert_eq!(r["called"], false);
            assert_eq!(r["files"].as_array().unwrap().len(), 2);
            assert_eq!(l.checks(), 1);
            assert_eq!(l.head(), before);
            assert_eq!(l.read("app/greet.js"), GREET);
            assert_eq!(l.read("app/other.js"), OTHER);
            let accepted = l.project(&[&args[..], &["--commit"]].concat()).ok_json();
            assert_eq!(accepted["commit"], l.head());
            assert_eq!(l.git(&["rev-parse", "HEAD^"]), before);
            assert_eq!(l.read("app/greet.js"), PATCHED);
            assert!(l.read("app/other.js").contains("updated"));
            assert_eq!(l.checks(), 2);
            assert!(l.calls().is_empty());
            l.clean();
        },
    );
    scenario(
        "A conflict, failed check or invalid part blocks the entire batch",
        &[632],
        || {
            let l = Lab::greeting("greeting");
            let a = input(&l, "app/greet.js", "one.json", "'hello'", "'later'");
            let b = input(
                &l,
                "app/other.js",
                "two.json",
                "UNUSED_OTHER_MARKER",
                "updated",
            );
            let conflict = input(&l, "app/greet.js", "overlap.json", "'later'", "'hi'");
            let other = input(&l, "other.js", "not-allowed.json", "x", "y");
            let before = l.head();
            for bad in [&conflict, &a, &other] {
                l.project(&["apply", PROFILE, &a, "--with", bad, "--commit"])
                    .fail();
            }
            l.project(&["apply", PROFILE, &a, "--with"]).fail();
            l.project(&["apply", PROFILE, &a, "--with", &b, "--with", &a])
                .fail();
            assert_eq!(l.checks(), 0);
            l.project(&["apply", PROFILE, &a, "--with", &b, "--commit"])
                .fail();
            assert_eq!(l.checks(), 1);
            assert_eq!(l.head(), before);
            assert_eq!(l.read("app/greet.js"), GREET);
            assert_eq!(l.read("app/other.js"), OTHER);
            assert!(l.calls().is_empty());
            l.clean();
        },
    );
}
