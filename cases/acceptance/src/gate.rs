use crate::lab::*;
use serde_json::{json, Value};

fn findings<'a>(items: impl IntoIterator<Item = (&'a str, i64, i64)>) -> Value {
    items
        .into_iter()
        .map(|(frame, limit, actual)| {
            json!({"frame": frame, "limit": limit, "actual": actual, "excess": actual - limit})
        })
        .collect()
}

/// Evaluates the base fixture with `changes` applied and compares the whole result.
fn check(
    changes: &[(&str, Value)],
    verdict: &str,
    breaches: &[(&str, i64, i64)],
    warning: Option<i64>,
    reason: &str,
) {
    let mut input = json!({
        "measured": {"edit_build_ms": 10, "hot_check_ms": 100, "release_build_ms": 10,
            "release_exe_bytes": 1000, "target_bytes": 100, "exe_bytes": 1000},
        "frames": {"edit_build_ms": 10, "hot_check_ms": 1000, "release_exe_bytes": 2000,
            "target_bytes": 200},
        "row": {"exe_growth_bytes": 0, "target_growth_bytes": 10},
        "baseline": {"hot_check_ms": 100, "exe_bytes": 1000, "release_exe_bytes": 1000,
            "target_bytes": 100}
    });
    for (pointer, value) in changes {
        *input.pointer_mut(pointer).expect("unknown fixture field") = value.clone();
    }
    let lab = Lab::new();
    let mut command = lab.product("node");
    command
        .arg(source().join("scripts/gate.mjs"))
        .arg("--evaluate")
        .env("PATH", lab.minimal_path());
    let out = lab.launch(&mut command, input.to_string().as_bytes());

    let (code, next_action) = match verdict {
        "green" => (0, "land"),
        "refused" => (1, "replan"),
        _ => (2, "fix"),
    };
    assert_eq!(out.code, code, "{}", out.stderr);
    let mut want = json!({
        "verdict": verdict,
        "breaches": findings(breaches.iter().copied()),
        "next_action": next_action
    });
    if verdict != "failed" {
        want["warnings"] = findings(warning.map(|actual| ("hot_check_step", 110, actual)));
    }
    if verdict == "refused" {
        want["failed_step"] = json!("frames");
        want["reason"] = json!(reason);
    }
    assert_eq!(out.json(), want);
}

pub fn run() {
    scenario("gate equal measurements are green", &[541], || {
        check(&[], "green", &[], None, "")
    });
    scenario("gate release build time is not limited", &[542], || {
        check(
            &[("/measured/release_build_ms", json!(19893))],
            "green",
            &[],
            None,
            "",
        )
    });
    scenario("gate missing release build time fails", &[543], || {
        check(
            &[("/measured/release_build_ms", Value::Null)],
            "failed",
            &[],
            None,
            "",
        )
    });
    scenario(
        "gate working build time over frame is refused",
        &[544],
        || {
            check(
                &[
                    ("/measured/edit_build_ms", json!(15001)),
                    ("/frames/edit_build_ms", json!(15000)),
                ],
                "refused",
                &[("edit_build_ms", 15000, 15001)],
                None,
                "edit_build_ms 15001 > 15000",
            )
        },
    );
    scenario("gate release size over frame is refused", &[545], || {
        check(
            &[("/measured/release_exe_bytes", json!(2001))],
            "refused",
            &[
                ("release_exe_bytes", 2000, 2001),
                ("release_exe_step", 1100, 2001),
            ],
            None,
            "release_exe_bytes 2001 > 2000, release_exe_step 2001 > 1100",
        )
    });
    scenario("gate hot check over frame is refused", &[546], || {
        check(
            &[
                ("/measured/hot_check_ms", json!(101)),
                ("/frames/hot_check_ms", json!(100)),
            ],
            "refused",
            &[("hot_check_ms", 100, 101)],
            None,
            "hot_check_ms 101 > 100",
        )
    });
    scenario("gate hot check step only warns", &[547], || {
        check(
            &[("/measured/hot_check_ms", json!(111))],
            "green",
            &[],
            Some(111),
            "",
        )
    });
    scenario("gate hot check at ceiling stays green", &[548], || {
        check(
            &[("/measured/hot_check_ms", json!(1000))],
            "green",
            &[],
            Some(1000),
            "",
        )
    });
    scenario("gate hot check above ceiling is refused", &[549], || {
        check(
            &[("/measured/hot_check_ms", json!(1001))],
            "refused",
            &[("hot_check_ms", 1000, 1001)],
            Some(1001),
            "hot_check_ms 1001 > 1000",
        )
    });
    scenario(
        "gate hot warning with executable step refusal",
        &[550],
        || {
            check(
                &[
                    ("/measured/hot_check_ms", json!(111)),
                    ("/measured/exe_bytes", json!(1101)),
                ],
                "refused",
                &[("exe_step", 1100, 1101)],
                Some(111),
                "exe_step 1101 > 1100",
            )
        },
    );
    scenario("gate hot check step edge does not warn", &[551], || {
        check(
            &[("/measured/hot_check_ms", json!(110))],
            "green",
            &[],
            None,
            "",
        )
    });
    scenario("gate reports two breached limits exactly", &[552], || {
        check(
            &[
                ("/measured/hot_check_ms", json!(1001)),
                ("/measured/exe_bytes", json!(1101)),
            ],
            "refused",
            &[("hot_check_ms", 1000, 1001), ("exe_step", 1100, 1101)],
            Some(1001),
            "hot_check_ms 1001 > 1000, exe_step 1101 > 1100",
        )
    });
    scenario("gate executable size step is refused", &[553], || {
        check(
            &[("/measured/exe_bytes", json!(1101))],
            "refused",
            &[("exe_step", 1100, 1101)],
            None,
            "exe_step 1101 > 1100",
        )
    });
    scenario("gate release size step is refused", &[554], || {
        check(
            &[("/measured/release_exe_bytes", json!(1101))],
            "refused",
            &[("release_exe_step", 1100, 1101)],
            None,
            "release_exe_step 1101 > 1100",
        )
    });
    scenario("gate target growth cannot be traded", &[555], || {
        check(
            &[("/measured/target_bytes", json!(106))],
            "refused",
            &[("target_growth_bytes", 5, 6)],
            None,
            "target_growth_bytes 6 > 5",
        )
    });
    scenario("gate accepts row without growth allowances", &[556], || {
        check(&[("/row", json!({}))], "green", &[], None, "")
    });
    scenario("gate missing working build time fails", &[557], || {
        check(
            &[("/measured/edit_build_ms", Value::Null)],
            "failed",
            &[],
            None,
            "",
        )
    });
    scenario("gate ordinary row without baseline fails", &[558], || {
        check(&[("/baseline", Value::Null)], "failed", &[], None, "")
    });
    scenario(
        "gate baseline row needs no previous baseline",
        &[559],
        || {
            check(
                &[
                    ("/row", json!({"baseline": true})),
                    ("/baseline", Value::Null),
                ],
                "green",
                &[],
                None,
                "",
            )
        },
    );
}
