use crate::lab::*;
use serde_json::{json, Value};

const UUID: &str = "00000000-0000-4000-8000-000000000000";

fn api(l: &Lab, method: &str, args: Value) -> Value {
    l.api("project-work", method, args)
}
fn refused(v: &Value, part: &str) {
    let message = v["error"]
        .as_str()
        .unwrap_or_else(|| panic!("expected refusal: {v}"));
    assert!(message.contains(part), "{message}");
}
fn output(o: &Out) -> String {
    format!("{}{}", o.stdout, o.stderr)
}
fn deny(o: &Out, part: &str) {
    o.fail();
    let text = output(o);
    assert!(
        text.contains(part),
        "missing '{part}' in: {}",
        text.chars().take(640).collect::<String>()
    );
}
fn called(l: &Lab, role: &str) -> bool {
    l.calls().iter().any(|r| r == role)
}
fn plain() -> Value {
    json!({"prove":null,"regression":false,"review":false})
}
fn regression() -> Value {
    json!({"prove":null,"regression":true,"review":false})
}
fn proving(name: &str) -> Value {
    json!({"prove":name,"regression":false,"review":false})
}
fn passing() -> Value {
    json!({"__fixtureCall__":{"return":{"checks":[{"name":"unit","code":0,"ms":5},{"name":"lint","code":0,"ms":5}]}}})
}
fn failing(checks: Value, failure: &str) -> Value {
    json!({"__fixtureCall__":{"throw":{"message":"hidden-log-text","failure":failure,"checks":checks}}})
}
fn baseline(l: &Lab, fake: Value, work: Value) -> Value {
    let profile = json!({"checks":[{"name":"unit"},{"name":"lint"}]});
    api(l, "baselineFor", json!([fake, "demo", profile, work]))
}
fn review(l: &Lab, work: Value, plan: Value) -> bool {
    let v = api(l, "needsReview", json!([work, plan]));
    v["value"]
        .as_bool()
        .unwrap_or_else(|| panic!("expected boolean: {v}"))
}

fn parsing() {
    scenario(
        "work arguments are parsed, stripped and ordered",
        &[245, 246],
        || {
            let l = Lab::greeting("greeting");
            l.phase("work", &["--prove", "greeting", "--stop-after", "plan"])
                .ok();
            assert!(l.checks() >= 1);
            assert!(!l.calls().is_empty());
            assert!(!called(&l, "author") && !called(&l, "review"));

            let parsed = api(&l, "parseWork", json!([["P", "G"]]));
            assert_eq!(parsed["value"]["args"], json!(["P", "G"]));
            assert_eq!(parsed["value"]["work"], plain());
            assert_eq!(parsed["immutable"], true);
            assert_eq!(parsed["frozen"]["args"], true);
            assert_eq!(parsed["frozen"]["work"], true);

            let full = api(
                &l,
                "parseWork",
                json!([["P", "G", "--commit", "--review", "--prove", "unit", "--resume", UUID]]),
            );
            assert_eq!(
                full["value"]["args"],
                json!(["P", "G", "--resume", UUID, "--commit"])
            );
            assert_eq!(
                full["value"]["work"],
                json!({"prove":"unit","regression":false,"review":true})
            );

            let stopped = api(
                &l,
                "parseWork",
                json!([[
                    "P",
                    "G",
                    "--stop-after",
                    "plan",
                    "--regression",
                    "--resume",
                    UUID
                ]]),
            );
            assert_eq!(
                stopped["value"]["args"],
                json!(["P", "G", "--resume", UUID, "--stop-after", "plan"])
            );
            assert_eq!(stopped["value"]["work"], regression());
        },
    );

    scenario(
        "invalid work arguments are refused with usage",
        &[247, 258],
        || {
            let l = Lab::greeting("greeting");
            let out = l.phase("work", &["--prove", "greeting", "--unknown"]);
            deny(&out, "usage project work");
            assert_eq!(l.checks(), 0);
            assert!(l.calls().is_empty());

            let short = &UUID[..8];
            let bad = [
                json!([]),
                json!(["P"]),
                json!(["-P", "G"]),
                json!(["P", "-G"]),
                json!(["P", "G", "--prove", "unit", "--regression"]),
                json!(["P", "G", "--commit"]),
                json!([
                    "P",
                    "G",
                    "--resume",
                    UUID,
                    "--commit",
                    "--stop-after",
                    "plan"
                ]),
                json!(["P", "G", "--review", "--review"]),
                json!(["P", "G", "--resume", "nope"]),
                json!(["P", "G", "--resume", short]),
                json!(["P", "G", "--resume", short, "--commit"]),
                json!(["P", "G", "--stop-after", "commit"]),
                json!(["P", "G", "--prove", "Bad Name"]),
                json!(["P", "G", "--unknown"]),
                json!(["P", "G", "--prove"]),
                json!(["P", "G", "--resume"]),
                json!(["P", "G", "--stop-after"]),
            ];
            for args in bad {
                refused(&api(&l, "parseWork", json!([args])), "usage project work");
            }
            let usage = api(&l, "parseWork", json!([["P", "G", "--unknown"]]));
            for part in [
                "usage project work",
                " auto ",
                "--trust-here",
                "--prove NAME",
                "--regression",
                "--resume UUID [--commit]",
            ] {
                refused(&usage, part);
            }
        },
    );
}

fn baselines() {
    scenario(
        "unknown check stops early and baseline runs once",
        &[248, 249],
        || {
            let l = Lab::greeting("greeting");
            deny(
                &l.phase("work", &["--prove", "missing"]),
                "unknown check missing",
            );
            assert_eq!(l.checks(), 0);
            let out = l.phase("work", &["--regression"]);
            deny(&out, "requires a passing baseline");
            assert!(!output(&out).contains("hidden-log-text"));
            assert_eq!(l.checks(), 1);
            assert!(l.calls().is_empty());

            let missing = baseline(&l, passing(), proving("missing"));
            refused(&missing, "unknown check missing");
            assert_eq!(missing["calls"], json!([]));
            let once = baseline(&l, passing(), regression());
            assert_eq!(once["calls"], json!([[["check", "demo"], {"silent":true}]]));
        },
    );

    scenario(
        "passing and failing baselines respect regression mode",
        &[250, 251],
        || {
            let green = Lab::greeting("valid");
            deny(
                &green.phase("work", &["--prove", "greeting"]),
                "use --regression",
            );
            assert_eq!(green.checks(), 1);
            assert!(green.calls().is_empty());
            green
                .phase("work", &["--regression", "--stop-after", "plan"])
                .ok();

            let red = Lab::greeting("greeting");
            deny(
                &red.phase("work", &["--regression"]),
                "requires a passing baseline",
            );
            assert!(red.calls().is_empty());

            refused(&baseline(&red, passing(), plain()), "use --regression");
            let result = baseline(&red, passing(), regression());
            assert_eq!(
                result["value"],
                json!({"kind":"regression","check":null,"checks":[{"name":"unit","code":0},{"name":"lint","code":0}]})
            );
            assert_eq!(result["immutable"], true);
            assert_eq!(result["frozen"]["checks"], true);
            let fake = failing(json!([{"name":"unit","code":1}]), "checks");
            refused(
                &baseline(&red, fake, regression()),
                "requires a passing baseline",
            );
        },
    );

    scenario(
        "failure evidence never carries logs or messages",
        &[252, 253],
        || {
            let l = Lab::greeting("greeting");
            let out = l.phase("work", &["--prove", "greeting", "--stop-after", "plan"]);
            out.ok();
            assert!(!output(&out).contains("hidden-log-text"));

            let outside = baseline(&l, failing(json!([]), "spawn"), plain());
            refused(&outside, "outside checks");
            assert!(!outside["error"].to_string().contains("hidden-log-text"));

            for work in [plain(), proving("lint")] {
                let fake = failing(
                    json!([{"name":"unit","code":0,"ms":1},{"name":"lint","code":1,"ms":2,"output":"hidden-log-text"}]),
                    "checks",
                );
                let result = baseline(&l, fake, work);
                assert_eq!(
                    result["value"],
                    json!({"kind":"red","check":"lint","checks":[{"name":"unit","code":0},{"name":"lint","code":1}]})
                );
                assert_eq!(result["immutable"], true);
                assert_eq!(result["frozen"]["checks"], true);
                assert_eq!(result["elements"]["checks"], json!([true, true]));
            }
        },
    );

    scenario("first failed check must be the proven one", &[254], || {
        let l = Lab::greeting("greeting");
        let profile = json!({
            "version":1,
            "name":"work",
            "files":["app/greet.js","app/other.js"],
            "checks":[l.probe("unit", "1"), l.probe("greeting", "greeting")]
        });
        l.write(PROFILE, profile.to_string());
        l.commit();
        deny(
            &l.phase("work", &["--prove", "greeting"]),
            "first failed check is unit, not greeting",
        );
        assert!(l.calls().is_empty());

        let fake = failing(
            json!([{"name":"unit","code":1},{"name":"lint","code":1}]),
            "checks",
        );
        refused(
            &baseline(&l, fake, proving("lint")),
            "first failed check is unit, not lint",
        );
    });
}

fn exit_codes() {
    scenario(
        "abnormal and missing failure codes are refused",
        &[255],
        || {
            let l = Lab::greeting("126");
            l.phase("work", &["--prove", "greeting"]).fail();
            assert_eq!(l.checks(), 1);
            assert!(l.calls().is_empty());
            let codes = json!([null, 0, 126, 127, 256, -1, 1.5]);
            for code in codes.as_array().unwrap() {
                let fake = failing(json!([{"name":"unit","code":code}]), "checks");
                let result = baseline(&l, fake, plain());
                assert!(result["error"].is_string(), "code {code}: {result}");
            }
        },
    );

    scenario("severe abnormal exits are never evidence", &[256], || {
        let l = Lab::greeting("137");
        deny(
            &l.phase("work", &["--prove", "greeting"]),
            "check greeting failed abnormally",
        );
        assert!(l.calls().is_empty());
        let message = "check unit failed abnormally";
        for code in [128, 130, 134, 137, 139, 143, 255] {
            let fake = failing(json!([{"name":"unit","code":code}]), "checks");
            refused(&baseline(&l, fake, plain()), message);
        }
        let one = failing(json!([{"name":"unit","code":137}]), "checks");
        refused(&baseline(&l, one, proving("unit")), message);
        let two = failing(
            json!([{"name":"unit","code":137},{"name":"lint","code":1}]),
            "checks",
        );
        refused(&baseline(&l, two, plain()), message);
    });

    scenario("ordinary failure codes remain red evidence", &[257], || {
        let l = Lab::greeting("2");
        l.phase("work", &["--prove", "greeting", "--stop-after", "plan"])
            .ok();
        assert!(!l.calls().is_empty());
        for code in [1, 2, 125] {
            let fake = failing(json!([{"name":"unit","code":code}]), "checks");
            assert_eq!(
                baseline(&l, fake, plain())["value"],
                json!({"kind":"red","check":"unit","checks":[{"name":"unit","code":code}]}),
                "code {code}"
            );
        }
    });
}

fn reviews() {
    scenario(
        "review follows explicit flags and plan risk",
        &[259],
        || {
            let flagged = Lab::greeting("greeting");
            flagged
                .phase(
                    "work",
                    &["--prove", "greeting", "--review", "--stop-after", "review"],
                )
                .ok();
            assert!(called(&flagged, "review"));

            let risky = Lab::greeting("greeting");
            risky.replies(
            "scope",
            &[json!({"steps":["change greeting"],"files":["app/greet.js"],"create":[],"risk":true})],
        );
            risky
                .phase("work", &["--prove", "greeting", "--stop-after", "review"])
                .ok();
            assert!(called(&risky, "review"));

            let calm = Lab::greeting("greeting");
            calm.phase("work", &["--prove", "greeting", "--stop-after", "write"])
                .ok();
            assert!(!called(&calm, "review"));

            let flag = json!({"prove":null,"regression":false,"review":true});
            assert!(review(&calm, flag, json!({})));
            assert!(review(&calm, regression(), json!({})));
            assert!(review(&calm, plain(), json!({"risk":true})));
            assert!(!review(&calm, plain(), json!({"risk":[]})));
            assert!(!review(&calm, plain(), json!({"paths":["src/util.mjs"]})));
        },
    );

    scenario(
        "review path matrix covers sensitive and created files",
        &[260, 261, 262, 263],
        || {
            let l = Lab::greeting("greeting");
            l.write("config/app.json", "{}\n");
            let profile = json!({
                "version":1,
                "name":"work",
                "files":["app/greet.js","app/other.js","config/app.json"],
                "checks":[l.probe("greeting", "greeting")]
            });
            l.write(PROFILE, profile.to_string());
            l.commit();
            l.replies(
            "scope",
            &[json!({"steps":["change greeting"],"files":["app/greet.js","config/app.json"],"create":[],"risk":false})],
        );
            l.phase("work", &["--prove", "greeting", "--stop-after", "review"])
                .ok();
            assert!(called(&l, "review"));

            for file in [
                ".github/workflows/ci.yml",
                "scripts/gateway.mjs",
                "release-notes",
                "install.sh",
                "src/update.js",
                "scripts/project-profile.mjs",
                "config/app.json",
                "auth/login.js",
                "credentials.txt",
                "security.md",
                "package-lock.json",
                "Cargo.lock",
                "db/migrations/001.sql",
                r".GitHub\CI.yml",
                r"DB\Migrations\002.sql",
            ] {
                assert!(review(&l, plain(), json!({"paths":[file]})), "{file}");
                assert!(review(&l, plain(), json!({"files":[file]})), "{file}");
            }

            assert!(!review(
                &l,
                plain(),
                json!({"paths":["src/util.mjs"],"commands":["install"]})
            ));
            assert!(review(&l, plain(), json!({"paths":"src/util.mjs"})));
            assert!(review(&l, plain(), json!({"files":[1]})));

            assert!(review(
                &l,
                plain(),
                json!({"create":["gateway/new-route.mjs"]})
            ));
            assert!(review(
                &l,
                plain(),
                json!({"create":[".github/workflows/new.yml"]})
            ));
            assert!(!review(
                &l,
                plain(),
                json!({"create":["src/new-module.mjs"]})
            ));
            assert!(review(&l, plain(), json!({"create":"src/new-module.mjs"})));
            assert!(review(&l, plain(), json!({"create":[1]})));

            for key in ["paths", "files", "create"] {
                for file in ["docs/author.md", "src/authority.mjs"] {
                    assert!(!review(&l, plain(), json!({(key):[file]})), "{key} {file}");
                }
                for file in ["src/authorize.mjs", "lib/oauth.js"] {
                    assert!(review(&l, plain(), json!({(key):[file]})), "{key} {file}");
                }
            }
        },
    );
}

pub fn run() {
    parsing();
    baselines();
    exit_codes();
    reviews();
}
