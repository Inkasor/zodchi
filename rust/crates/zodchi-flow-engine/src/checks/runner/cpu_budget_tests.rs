use super::super::workspace::{remove, temp_dir};
use super::{
    budgeted_extra, check_command, cpu_control_note, find_bash, load_cpu_budget, CheckCpuBudget,
    CommandEnvironment,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;
use zodchi_core::process::run;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let fixture = Self(temp_dir("cpu-budget", "contract").unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&fixture.0, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        remove(&self.0);
    }
}

fn budget(percent: u32, jobs: u32) -> CheckCpuBudget {
    CheckCpuBudget { percent, jobs }
}

#[test]
fn local_scopes_combine_without_loosening_either_limit() {
    let fixture = Fixture::new();
    let home = &fixture.0;
    let install = home.join("check-cpu-budget.json");
    let repositories = home.join("check-cpu-budgets");
    let repo = repositories.join("example.json");

    assert_eq!(load_cpu_budget(home, "example").unwrap(), None);
    assert!(!repositories.exists());

    fs::write(&install, br#"{"percent":60,"jobs":2}"#).unwrap();
    assert_eq!(
        load_cpu_budget(home, "example").unwrap(),
        Some(budget(60, 2))
    );

    fs::create_dir(&repositories).unwrap();
    fs::write(&repo, br#"{"percent":25,"jobs":6}"#).unwrap();
    assert_eq!(
        load_cpu_budget(home, "example").unwrap(),
        Some(budget(25, 2))
    );
    assert_eq!(
        load_cpu_budget(home, "another").unwrap(),
        Some(budget(60, 2))
    );

    fs::remove_file(&install).unwrap();
    assert_eq!(
        load_cpu_budget(home, "example").unwrap(),
        Some(budget(25, 6))
    );
    assert_eq!(load_cpu_budget(home, "another").unwrap(), None);
}

#[test]
fn invalid_budget_is_not_treated_as_absent() {
    let fixture = Fixture::new();
    let home = &fixture.0;
    fs::write(
        home.join("check-cpu-budget.json"),
        br#"{"percent":100,"jobs":256}"#,
    )
    .unwrap();
    assert_eq!(
        load_cpu_budget(home, "example").unwrap(),
        Some(budget(100, 256))
    );

    let repositories = home.join("check-cpu-budgets");
    fs::create_dir(&repositories).unwrap();
    let repo = repositories.join("example.json");
    let expected = format!(
        "Invalid check CPU budget {}: expected only integer percent (1..=100) and jobs (1..=256).",
        repo.display()
    );
    for text in [
        "{",
        "null",
        r#"{"percent":0,"jobs":2}"#,
        r#"{"percent":101,"jobs":2}"#,
        r#"{"percent":25,"jobs":0}"#,
        r#"{"percent":25,"jobs":257}"#,
        r#"{"percent":25,"jobs":2.0}"#,
        r#"{"percent":"25","jobs":2}"#,
        r#"{"percent":25}"#,
        r#"{"percent":25,"jobs":2,"other":true}"#,
    ] {
        fs::write(&repo, text).unwrap();
        assert_eq!(
            load_cpu_budget(home, "example").unwrap_err().0,
            expected,
            "{text}"
        );
    }

    fs::write(&repo, br#"{"percent":1,"jobs":1}"#).unwrap();
    assert_eq!(
        load_cpu_budget(home, "example").unwrap(),
        Some(budget(1, 1))
    );
}

#[test]
fn opaque_existing_settings_are_preserved() {
    let declared = BTreeMap::from([("CARGO_BUILD_JOBS".into(), "-1".into())]);
    let extra = budgeted_extra(Some(&declared), budget(25, 3), |key| match key {
        "CARGO_BUILD_JOBS" => Some(OsString::from("1")),
        "RUST_TEST_THREADS" => Some(OsString::from("not-a-number")),
        _ => None,
    });
    assert_eq!(
        extra,
        BTreeMap::from([
            ("CARGO_BUILD_JOBS".into(), "-1".into()),
            ("RAYON_NUM_THREADS".into(), "3".into()),
        ])
    );
}

#[test]
fn native_control_is_attempted_only_for_an_active_budget_and_reports_the_result() {
    assert_eq!(
        cpu_control_note(None, |_| panic!("an unset budget must not configure a job")),
        ""
    );
    let requested = Some(budget(25, 3));
    let mut calls = Vec::new();
    assert_eq!(
        cpu_control_note(requested, |rate| {
            calls.push(rate);
            Some(Ok(()))
        }),
        "Check CPU budget: requested 25%; Windows job hard cap configured; tool jobs hint 3."
    );
    assert_eq!(calls, vec![2500]);
    assert_eq!(
        cpu_control_note(requested, |_| None),
        "Check CPU budget: requested 25%; no native hard cap on this platform; tool jobs hint 3."
    );
    assert_eq!(
        cpu_control_note(requested, |_| Some(Err(std::io::Error::other("fixture")))),
        "Check CPU budget: requested 25%; Windows job hard cap not applied; tool jobs hint 3."
    );
}

#[test]
fn gated_bash_receives_capped_tool_defaults_and_literal_declared_values() {
    let fixture = Fixture::new();
    let bash = find_bash();
    let log = fixture.0.join("check.log");
    let declared = BTreeMap::from([
        ("APP_CPU_NOTE".into(), "literal $value; two words".into()),
        ("CARGO_BUILD_JOBS".into(), "1".into()),
        ("RUST_TEST_THREADS".into(), "8".into()),
    ]);
    let environment = CommandEnvironment {
        repo: None,
        extra: Some(&declared),
    };
    let command = check_command(
        &bash,
        r#"printf '%s\n' "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" "$RAYON_NUM_THREADS" "$APP_CPU_NOTE""#,
        &fixture.0,
        &log,
        &environment,
        None,
        Some(budget(25, 3)),
        |key| match key {
            "CARGO_BUILD_JOBS" => Some(OsString::from("5")),
            "RUST_TEST_THREADS" => Some(OsString::from("2")),
            _ => None,
        },
    );
    let ran = run(command, b"go\n", &fixture.0, Duration::from_secs(4)).unwrap();
    assert!(!ran.timed_out);
    assert_eq!(ran.code, Some(0));
    let stdout = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        vec!["1", "2", "3", "literal $value; two words"]
    );
}

#[test]
fn gated_bash_without_a_budget_keeps_declared_tool_defaults() {
    let fixture = Fixture::new();
    let bash = find_bash();
    let log = fixture.0.join("check.log");
    let declared = BTreeMap::from([
        ("CARGO_BUILD_JOBS".into(), "7".into()),
        ("RUST_TEST_THREADS".into(), "8".into()),
        ("RAYON_NUM_THREADS".into(), "9".into()),
    ]);
    let environment = CommandEnvironment {
        repo: None,
        extra: Some(&declared),
    };
    let command = check_command(
        &bash,
        r#"printf '%s\n' "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" "$RAYON_NUM_THREADS""#,
        &fixture.0,
        &log,
        &environment,
        None,
        None,
        |_| panic!("an unset budget must not look up tool limits"),
    );
    let ran = run(command, b"go\n", &fixture.0, Duration::from_secs(4)).unwrap();
    assert!(!ran.timed_out);
    assert_eq!(ran.code, Some(0));
    let stdout = String::from_utf8(ran.stdout).unwrap();
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["7", "8", "9"]);
}
