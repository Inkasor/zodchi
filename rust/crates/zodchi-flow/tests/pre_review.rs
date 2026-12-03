//! Frozen P1a contracts: pure selection and one real check/fix/review sequence.

use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_engine::verify::levels::{pre_review::select_pre_review, Policy};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

fn check(id: &str, cmd: &str, timeout_sec: u64) -> Value {
    json!({"id": id, "cmd": cmd, "timeoutSec": timeout_sec})
}

fn area(paths: &[&str]) -> Value {
    json!({
        "paths": paths,
        "cargo": ["shared-crate"],
        "e2e": [],
        "commands": ["exit 0"]
    })
}

fn levels() -> Value {
    json!({
        "version": 1,
        "package": ["exit 0"],
        "integration": {
            "areas": [
                area(&["z/src/", "shared.rs"]),
                area(&["a/file"]),
                area(&["shared.rs"]),
                area(&["no-fast/"])
            ],
            "fallback": {"cargo": [], "e2e": ["smoke"], "commands": ["exit 91"]}
        },
        "release": {"run": "ci"}
    })
}

fn parse(value: &Value) -> Result<Policy, String> {
    Policy::parse("base", "seed", "blob".into(), value)
        .map(|(policy, _)| policy)
        .map_err(|error| error.to_string())
}

#[test]
fn selects_fast_checks_in_policy_order_and_reports_missing_area_checks() {
    let mut value = levels();
    value["preReview"] = json!({
        "always": [check("global", "printf global", 1)],
        "areas": {
            "a/file": [check("a.unit", "printf a", 600)],
            "shared.rs": [],
            "z/src/": [
                check("z.second", "printf second", 30),
                check("z.first", "printf first", 15)
            ]
        }
    });
    let policy = parse(&value).unwrap();
    struct Case {
        paths: &'static [&'static str],
        ids: &'static [&'static str],
        matched: &'static [&'static str],
        without_checks: &'static [&'static str],
    }
    let cases = [
        Case {
            paths: &[],
            ids: &["global"],
            matched: &[],
            without_checks: &[],
        },
        Case {
            paths: &["a/file/child", "z/src-old/lib.rs", "unmapped.txt"],
            ids: &["global"],
            matched: &[],
            without_checks: &[],
        },
        Case {
            // The old and new paths of a move are both inputs.
            paths: &["a/file", "z/src/old.rs", "z/src/old.rs"],
            ids: &["global", "z.second", "z.first", "a.unit"],
            matched: &["z/src/", "a/file"],
            without_checks: &[],
        },
        Case {
            paths: &["no-fast/deleted.rs", "shared.rs"],
            ids: &["global", "z.second", "z.first"],
            matched: &["z/src/", "shared.rs", "no-fast/"],
            without_checks: &["shared.rs", "no-fast/"],
        },
    ];
    for case in cases {
        let selected = select_pre_review(case.paths, &policy).unwrap();
        let ids: Vec<_> = selected.checks.iter().map(|row| row.id.as_str()).collect();
        fn strings(items: &[String]) -> Vec<&str> {
            items.iter().map(String::as_str).collect()
        }
        assert_eq!(ids, case.ids, "{:?}", case.paths);
        assert_eq!(
            strings(&selected.matched_areas),
            case.matched,
            "{:?}",
            case.paths
        );
        assert_eq!(
            strings(&selected.areas_without_checks),
            case.without_checks,
            "{:?}",
            case.paths
        );
    }
    let selected = select_pre_review(&["a/file", "z/src/old.rs"], &policy).unwrap();
    let commands: Vec<_> = selected
        .checks
        .iter()
        .map(|row| (row.cmd.as_str(), row.timeout_sec))
        .collect();
    assert_eq!(
        commands,
        [
            ("printf global", 1),
            ("printf second", 30),
            ("printf first", 15),
            ("printf a", 600),
        ]
    );
}

#[test]
fn validates_only_opted_in_pre_review_policy() {
    let mut value = levels();
    assert!(select_pre_review(&["z/src/lib.rs"], &parse(&value).unwrap()).is_none());
    value["preReview"] = json!({});
    let policy = parse(&value).unwrap();
    let selected = select_pre_review(&["a/file"], &policy).unwrap();
    assert!(selected.checks.is_empty());
    assert_eq!(selected.areas_without_checks, ["a/file"]);

    for invalid in [
        Value::Null,
        json!({"all": []}),
        json!({"always": "exit 0"}),
        json!({"areas": []}),
        json!({"areas": {"unknown/": []}}),
        json!({"areas": {"shared-crate": []}}),
        json!({"always": [{"id": "x", "cmd": "exit 0"}]}),
        json!({"always": [{"id": "x", "cmd": "exit 0", "timeoutSec": 1.5}]}),
        json!({"always": [{"id": "x", "cmd": "exit 0", "timeoutSec": 1, "env": {}}]}),
        json!({"always": [check("bad id", "exit 0", 1)]}),
        json!({"always": [check("x", " \t", 1)]}),
        json!({"always": [check("x", "exit 0\0", 1)]}),
        json!({"always": [check("x", "exit 0", 0)]}),
        json!({"always": [check("x", "exit 0", 601)]}),
        json!({
            "always": [check("x", "exit 0", 1)],
            "areas": {"a/file": [check("x", "exit 1", 2)]}
        }),
    ] {
        value["preReview"] = invalid.clone();
        let error = parse(&value).unwrap_err();
        assert!(error.contains("preReview"), "{invalid}: {error}");
    }

    value["integration"]["areas"][1]["paths"][0] = json!("z/src/");
    value["preReview"] = json!({});
    assert!(parse(&value).unwrap_err().contains("preReview"));
    value.as_object_mut().unwrap().remove("preReview");
    assert!(parse(&value).is_ok());
}

const PACKAGE: &str = "printf 'package check\\n'";
const ALWAYS: &str = "printf 'global fast check\\n'";
const FAST: &str = "IFS= read -r state < code.txt; \
    if [ \"$state\" = green ]; then exit 0; fi; \
    printf 'P1a check saw red\\n'; \
    if [ ! -f retry-ready ]; then : > retry-ready; sleep 10; fi; exit 7";
const INTEGRATION: &str = "printf 'existing integration check\\n'";

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\nretry-ready\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("unrelated.txt"), "unchanged\n").unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    let mut active = area(&["code.txt"]);
    active["commands"] = json!([INTEGRATION]);
    let policy = json!({
        "levels": {
            "version": 1,
            "package": [PACKAGE],
            "integration": {
                "areas": [active, area(&["unrelated.txt"])],
                "fallback": {"cargo": [], "e2e": ["smoke"], "commands": ["exit 91"]}
            },
            "preReview": {
                "always": [check("global.fast", ALWAYS, 15)],
                "areas": {
                    "code.txt": [check("active.fast", FAST, 3)],
                    "unrelated.txt": [check("unrelated.fast", "exit 92", 15)]
                }
            },
            "release": {"run": "ci"}
        }
    });
    fs::write(repo.join(".zodchi/verify.json"), policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

#[test]
fn area_timeout_reaches_writer_before_review_and_fix_checks_the_new_tree() {
    let f = Scenario::copy_from(
        Template::prepared("pre-review-fast", seed),
        "Update code.txt to pass its committed check.\n",
    );
    f.writer("write", "red\n");
    f.writer("fix 1.1", "green\n");
    f.review(1, true);
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let waiting = f
        .start(
            "code-package",
            json!({
                "label": "pre-review", "repo": f.repo(), "brief": f.brief(),
                "files": ["code.txt"], "mode": "agent", "isolated": true,
                "rounds": 1, "fixes": 1, "continuations": 0,
                "models": {
                    "writer": {"candidates": [model("fake-writer")]},
                    "reviewer": {"candidates": [model("fake-reviewer")]}
                }
            }),
        )
        .expect_code(2)
        .json();
    assert!(waiting["question"]
        .as_str()
        .unwrap()
        .contains("Checks reached their time limit"));
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(f.turns().len(), 1);
    f.reply(id, "retry").expect_code(0);
    let out = f.resume(id).expect_code(0).json();
    assert_eq!(out["approved"], true);

    let turns = f.turns();
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["write", "fix 1.1", "review 1"]);
    let fix_prompt = turns[1]["prompt"].as_str().unwrap();
    assert!(fix_prompt.contains("active.fast"), "{fix_prompt}");
    assert!(fix_prompt.contains("P1a check saw red"), "{fix_prompt}");

    let events = f.events(out["runId"].as_str().unwrap());
    let plans: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "pre-review plan")
        .collect();
    assert_eq!(plans.len(), 2);
    assert_ne!(plans[0]["tree"], plans[1]["tree"]);
    let blob = f.git(&["rev-parse", "HEAD:.zodchi/verify.json"]);
    for (plan, step, red) in [
        (plans[0], "checks 1", true),
        (plans[1], "checks 1.1", false),
    ] {
        assert_eq!(plan["phase"], "preReview");
        assert_eq!(plan["step"], step);
        assert_eq!(plan["round"], 1);
        assert_eq!(plan["policyBlob"].as_str(), Some(blob.as_str()));
        assert_eq!(plan["checkIds"], json!(["global.fast", "active.fast"]));
        assert_eq!(plan["matchedAreas"], json!(["code.txt"]));
        assert_eq!(plan["areasWithoutChecks"], json!([]));
        let ended: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "check ended" && e["step"] == step)
            .collect();
        assert_eq!(ended.len(), 4);
        for event in &ended {
            assert_eq!(event["tree"], plan["tree"]);
            assert!(event["seq"].as_u64().unwrap() > plan["seq"].as_u64().unwrap());
        }
        assert_eq!(ended[0]["result"]["command"], PACKAGE);
        assert_eq!(ended[1]["result"]["command"], ALWAYS);
        assert_eq!(ended[1]["result"]["checkId"], "global.fast");
        assert_eq!(ended[1]["result"]["timeoutSec"], 15);
        assert_eq!(ended[2]["result"]["command"], FAST);
        assert_eq!(ended[2]["result"]["checkId"], "active.fast");
        assert_eq!(ended[2]["result"]["timeoutSec"], 3);
        if red {
            assert_eq!(ended[2]["result"]["exitCode"], Value::Null);
            assert_eq!(ended[3]["result"]["command"], FAST);
            assert_eq!(ended[3]["result"]["exitCode"], 7);
        } else {
            assert_eq!(ended[2]["result"]["exitCode"], 0);
            assert_eq!(ended[3]["result"]["command"], INTEGRATION);
        }
    }
    assert!(!events.iter().any(|e| e["result"]["command"] == "exit 92"));
}
