use crate::lab::*;
use serde_json::{json, Value};

const FROZEN: [&str; 8] = [
    "scripts/check.mjs",
    "scripts/verify.mjs",
    "tests/x.mjs",
    "checks/c.mjs",
    "src/__tests__/y.js",
    "src/a.spec.js",
    "src/b.test.mjs",
    "scripts/test-z.mjs",
];
const GATES: [&str; 3] = [
    "scripts/gate.mjs",
    "scripts/hook.mjs",
    "scripts/caf\u{e9}.mjs",
];

fn fixture() -> Value {
    let mut files = vec!["src/a.mjs", "src/b.mjs"];
    files.extend(FROZEN);
    json!({"name":"fixture","files":files,
        "create":["src/new.mjs","src/other.mjs","tests/new.mjs"],
        "checks":[
            {"name":"first","argv":["node","./scripts/check.mjs"]},
            {"name":"second","argv":["node",".\\scripts\\verify.mjs"]}
        ],
        "tools":{}})
}

fn gated() -> Value {
    let mut files = vec!["src/a.mjs"];
    files.extend(GATES);
    json!({"name":"gated","files":files,"create":GATES,
        "checks":[{"name":"gate","argv":["node","SCRIPTS\\Gate.mjs","--import=./scripts/./HOOK.mjs","scripts/cafe\u{301}.mjs"]}],
        "tools":{}})
}

fn narrow(l: &Lab, profile: &Value, scope: &Value) -> Value {
    l.api("project-cycle", "restrictScope", json!([profile, scope]))
}

fn allowed(l: &Lab, profile: &Value, scope: &Value) -> Value {
    let r = narrow(l, profile, scope);
    assert!(r.get("error").is_none(), "{scope}: {r}");
    assert_eq!(&r["args"][0], profile);
    assert_eq!(&r["args"][1], scope);
    r
}

fn refused(l: &Lab, profile: &Value, scope: &Value, reason: &str) {
    let r = narrow(l, profile, scope);
    assert!(
        r["error"].as_str().is_some_and(|e| e.contains(reason)),
        "{scope}: {r}"
    );
    assert!(r.get("value").is_none());
    assert_eq!(&r["args"][0], profile);
    assert_eq!(&r["args"][1], scope);
}

fn frozen_both(l: &Lab, profile: &Value, base: &str, file: &str) {
    let reason = "scope file is frozen";
    refused(l, profile, &json!({"files":[file]}), reason);
    refused(l, profile, &json!({"files":[base],"create":[file]}), reason);
}

fn shared(r: &Value, key: &str) -> bool {
    r["same"]
        .as_array()
        .is_some_and(|keys| keys.iter().any(|k| k == key))
}

fn project(files: &[&str], create: &[&str], extra: Option<&str>) -> Lab {
    let l = Lab::greeting("greeting");
    for file in files {
        if !l.path(file).exists() {
            l.write(file, OTHER);
        }
    }
    let mut check = l.probe("greeting", "greeting");
    if let Some(arg) = extra {
        check["argv"].as_array_mut().unwrap().push(json!(arg));
    }
    let mut profile = json!({"version":1,"name":"work","files":files,"checks":[check]});
    for rel in create {
        if let Some((dir, _)) = rel.rsplit_once('/') {
            if !l.path(dir).exists() {
                l.write(&format!("{dir}/keep.txt"), "tracked parent\n");
            }
        }
    }
    if !create.is_empty() {
        profile["create"] = json!(create);
    }
    l.write(PROFILE, profile.to_string());
    l.commit();
    l
}

fn choice(files: &[&str], create: &[&str]) -> Value {
    json!({"steps":["change greeting"],"files":files,"create":create,"risk":false})
}

fn shell(l: &Lab, reply: Value) -> Out {
    l.replies("scope", &[reply]);
    l.phase("work", &["--prove", "greeting", "--stop-after", "plan"])
}

fn accept(l: &Lab, files: &[&str], create: &[&str]) {
    let head = l.head();
    shell(l, choice(files, create)).ok();
    let calls = l.calls();
    assert!(calls.iter().any(|role| role == "scope"));
    assert!(!calls.iter().any(|role| role == "author"));
    assert_eq!(l.head(), head);
    l.clean();
}

fn reject(l: &Lab, reply: Value) {
    let head = l.head();
    l.replies("scope", &[reply]);
    let out = l.phase("work", &["--prove", "greeting", "--stop-after", "write"]);
    out.fail();
    assert!(!out.stderr.trim().is_empty() || !out.stdout.trim().is_empty());
    let calls = l.calls();
    assert!(calls.iter().any(|role| role == "scope"));
    assert!(!calls.iter().any(|role| role == "plan" || role == "author"));
    assert_eq!(l.head(), head);
    l.clean();
}

pub fn run() {
    scenario("scope keeps exact subset", &[220], || {
        let l = Lab::greeting("greeting");
        accept(&l, &["app/greet.js"], &[]);
        let profile = fixture();
        let scope = json!({"files":["src/b.mjs","src/a.mjs"],"create":["src/new.mjs"]});
        let r = allowed(&l, &profile, &scope);
        assert_eq!(r["value"]["files"], scope["files"]);
        assert_eq!(r["value"]["create"], scope["create"]);
        assert_eq!(r["value"]["checks"], profile["checks"]);
        assert_eq!(r["value"]["tools"], profile["tools"]);
        assert!(shared(&r, "checks") && shared(&r, "tools"));
    });

    scenario("scope omits empty create", &[221], || {
        let l = Lab::greeting("greeting");
        accept(&l, &["app/greet.js"], &[]);
        let mut bare = fixture();
        bare.as_object_mut().unwrap().remove("create");
        for (profile, scope) in [
            (fixture(), json!({"files":["src/a.mjs"]})),
            (fixture(), json!({"files":["src/a.mjs"],"create":[]})),
            (bare, json!({"files":["src/a.mjs"]})),
        ] {
            let r = allowed(&l, &profile, &scope);
            assert!(r["value"].is_object());
            assert!(r["value"].get("create").is_none());
            assert_eq!(r["value"]["files"], json!(["src/a.mjs"]));
        }
    });

    scenario("scope refuses shape and expansion", &[222], || {
        for reply in [
            Value::Null,
            json!({"steps":["change greeting"],"files":"app/greet.js","create":[],"risk":false}),
            choice(&["app/missing.js"], &[]),
            choice(&["app/greet.js"], &["app/added.js"]),
        ] {
            reject(&Lab::greeting("greeting"), reply);
        }
        let l = Lab::greeting("greeting");
        reject(&l, choice(&["outside.js"], &[]));
        for scope in [
            Value::Null,
            json!([]),
            json!({}),
            json!({"files":[]}),
            json!({"files":"src/a.mjs"}),
            json!({"files":["src/a.mjs"],"create":"src/new.mjs"}),
            json!({"files":["src/a.mjs"],"extra":true}),
            json!({"files":["src/missing.mjs"]}),
            json!({"files":["src/new.mjs"]}),
            json!({"files":["./src/a.mjs"]}),
            json!({"files":["src\\a.mjs"]}),
            json!({"files":["src/a.mjs","src/a.mjs"]}),
            json!({"files":["src/a.mjs"],"create":["src/b.mjs"]}),
            json!({"files":["src/a.mjs"],"create":["src/new.mjs","src/new.mjs"]}),
        ] {
            refused(&l, &fixture(), &scope, "scope");
        }
    });

    scenario("scope freezes checks and tests", &[223], || {
        let files = ["app/greet.js", "app/other.js"];
        let hook = Some("--hook=./APP/./Other.js");
        accept(&project(&files, &[], hook), &["app/greet.js"], &[]);
        let l = project(&files, &[], hook);
        reject(&l, choice(&["app/other.js"], &[]));
        for file in FROZEN {
            refused(
                &l,
                &fixture(),
                &json!({"files":[file]}),
                "scope file is frozen",
            );
        }
        refused(
            &l,
            &fixture(),
            &json!({"files":["src/a.mjs"],"create":["tests/new.mjs"]}),
            "scope file is frozen",
        );
    });

    scenario("scope freezes spelled scripts", &[224], || {
        let l = project(
            &["app/greet.js", "app/other.js"],
            &[],
            Some("--import=APP\\OTHER.js"),
        );
        reject(&l, choice(&["app/other.js"], &[]));
        for file in GATES {
            frozen_both(&l, &gated(), "src/a.mjs", file);
        }
        let r = allowed(&l, &gated(), &json!({"files":["src/a.mjs"]}));
        assert_eq!(r["value"]["files"], json!(["src/a.mjs"]));
    });

    scenario("scope ignores case and dots", &[225], || {
        let files = ["app/greet.js", "checks/a.js"];
        let arg = Some("./CHECKS/a.js");
        accept(&project(&files, &[], arg), &["app/greet.js"], &[]);
        let l = project(&files, &[], arg);
        reject(&l, choice(&["checks/a.js"], &[]));
        for (file, arg) in [
            ("checks/a.js", "./CHECKS/a.js"),
            ("CHECKS/A.js", "checks/a.js"),
            ("bin/Run.js", "./BIN/run.js"),
        ] {
            let profile = json!({"files":[file],"checks":[{"name":"one","argv":["node",arg]}]});
            refused(
                &l,
                &profile,
                &json!({"files":[file]}),
                "scope file is frozen",
            );
        }
    });

    scenario("scope freezes test paths", &[226], || {
        let files = ["app/greet.js", "app/greet.test.js"];
        let create = ["tests/x.js"];
        accept(&project(&files, &create, None), &["app/greet.js"], &[]);
        reject(
            &project(&files, &create, None),
            choice(&["app/greet.test.js"], &[]),
        );
        let l = project(&files, &create, None);
        reject(&l, choice(&["app/greet.js"], &["tests/x.js"]));
        for file in [
            "test/x.js",
            "Tests/X.mjs",
            "specs/y.js",
            "src/__TESTS__/z.js",
            "checks/c.mjs",
            "src\\test\\w.js",
            "src/x.spec.ts",
            "src/y.test.js",
            "pkg/foo_test.go",
            "py/test_foo.py",
            "scripts/test-a.mjs",
        ] {
            let profile = json!({"files":["src/a.mjs",file],"create":[file]});
            frozen_both(&l, &profile, "src/a.mjs", file);
        }
    });

    scenario("scope accepts unrelated names", &[227], || {
        let files = [
            "app/greet.js",
            "app/contest.js",
            "app/latest.js",
            "app/attest.js",
        ];
        let create = ["app/testing.js", "app/protest/main.js"];
        let l = project(&files, &create, None);
        accept(&l, &files, &create);
        let profile = json!({
            "files":["src/contest.js","src/latest.mjs","src/attest.js"],
            "create":["src/testing.js","src/protest/main.js","lib/testimony.py"]
        });
        let r = allowed(&l, &profile, &profile);
        assert_eq!(r["value"]["files"], profile["files"]);
        assert_eq!(r["value"]["create"], profile["create"]);
    });

    scenario("scope never mutates inputs", &[228], || {
        let files = ["app/greet.js", "app/other.js"];
        let hook = Some("--hook=app/other.js");
        for accepted in [true, false] {
            let l = project(&files, &[], hook);
            let before = l.read(PROFILE);
            if accepted {
                accept(&l, &["app/greet.js"], &[]);
            } else {
                reject(&l, choice(&["app/other.js"], &[]));
            }
            assert_eq!(l.read(PROFILE), before);
        }
        let l = Lab::greeting("greeting");
        accept(&l, &["app/greet.js"], &[]);
        let r = allowed(&l, &gated(), &json!({"files":["src/a.mjs"]}));
        assert!(shared(&r, "checks"));
        assert_eq!(r["value"]["checks"], gated()["checks"]);
        refused(
            &l,
            &gated(),
            &json!({"files":["scripts/caf\u{e9}.mjs"]}),
            "scope file is frozen",
        );
    });
}
