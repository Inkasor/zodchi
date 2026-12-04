use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use zodchi_flow_engine::args;
use zodchi_flow_engine::checks::ProjectPaths;
use zodchi_flow_engine::git::Git;
use zodchi_flow_engine::verify::levels::{NamedPhase, Policy, MODE};
use zodchi_flow_engine::verify::CONFIG;

const FLOW_TEST: &str =
    "cargo test --locked --manifest-path rust/Cargo.toml --profile dev -p zodchi-flow --test";
const E2E: &str = "node scripts/e2e.mjs --cargo-profile check";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("zodchi-named-policy-{}-{next}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create policy fixture: {error}"),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    git: Git,
    paths: ProjectPaths,
    temp: TempDir,
}

impl Fixture {
    fn new(config: Option<&str>) -> Self {
        let temp = TempDir::new();
        let repo = temp.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        let paths = ProjectPaths::new(&temp.0.join("home"), &git).unwrap();
        let fixture = Self { git, paths, temp };
        if let Some(config) = config {
            fs::create_dir(repo.join(".zodchi")).unwrap();
            fixture.write_policy(config);
        }
        fixture.commit(config.is_some());
        fixture
    }

    fn write_policy(&self, text: &str) {
        fs::write(
            self.temp.0.join("repo").join(".zodchi").join("verify.json"),
            text,
        )
        .unwrap();
    }

    fn commit(&self, has_config: bool) -> String {
        if has_config {
            self.git.run(&["add", "-f", "--", CONFIG]).unwrap();
        }
        self.git
            .run(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "fixture",
            ])
            .unwrap();
        self.git.rev("HEAD").unwrap()
    }

    fn input(&self) -> Value {
        input(&self.temp.0.join("repo"))
    }
}

fn input(repo: &Path) -> Value {
    json!({
        "label": "named-policy", "brief": "brief.md", "repo": repo, "files": ["code.txt"]
    })
}

fn levels() -> Value {
    let area = |paths: &[&str]| {
        json!({
            "paths": paths, "cargo": ["shared-crate"], "e2e": [], "commands": ["exit 0"]
        })
    };
    json!({
        "version": 1, "package": ["exit 0"],
        "integration": {
            "areas": [area(&["z/src/", "shared.rs"]), area(&["a/file"])],
            "fallback": {"cargo": [], "e2e": ["smoke"], "commands": ["exit 91"]}
        },
        "release": {"run": "ci"}
    })
}

fn named_levels() -> Value {
    let mut value = levels();
    value["namedChecks"] = json!({
        "templates": {
            "flow-test": format!("{FLOW_TEST} {{target}}"),
            "e2e": format!("{E2E} {{target}}")
        },
        "checks": {
            "flow.pre-review": {
                "template": "flow-test", "target": "pre_review",
                "timeoutSec": 1, "uses": ["loop", "gap"]
            },
            "flow.shared": {
                "template": "flow-test", "target": "owner_answer_contract",
                "timeoutSec": 600, "uses": ["loop"]
            },
            "flow.owner-contract": {
                "template": "flow-test", "target": "owner_answer_contract",
                "timeoutSec": 600, "uses": ["loop", "gap"]
            },
            "flow.explicit": {
                "template": "flow-test", "target": "round_limit_owner",
                "timeoutSec": 20, "uses": ["loop"]
            },
            "flow.private-e2e": {
                "template": "e2e", "target": "flow-private-checks",
                "timeoutSec": 60, "uses": ["gap", "land"]
            }
        }
    });
    value["pathChecks"] = json!([
        {
            "paths": ["z/src/", "shared.rs"],
            "loop": ["flow.pre-review", "flow.shared"],
            "land": ["flow.private-e2e"]
        },
        {
            "paths": ["a/file"],
            "loop": ["flow.owner-contract", "flow.shared"],
            "land": ["flow.private-e2e"]
        }
    ]);
    value
}

fn parse_levels(value: &Value) -> Policy {
    Policy::parse("base", "seed", "blob".into(), value)
        .unwrap()
        .0
}

#[test]
fn affected_packages_include_reverse_dependency_edges_and_build_fallback() {
    let root = std::env::current_dir().unwrap();
    let manifest = |name: &str| root.join("crates").join(name).join("Cargo.toml");
    let metadata = json!({
        "workspace_members": ["base", "consumer", "other", "top"],
        "packages": [
            {"id": "base", "name": "base", "manifest_path": manifest("base"), "targets": [{"kind": ["custom-build"], "src_path": root.join("tools").join("codegen.rs")}]},
            {"id": "consumer", "name": "consumer", "manifest_path": manifest("consumer")},
            {"id": "other", "name": "other", "manifest_path": manifest("other")},
            {"id": "bridge", "name": "bridge", "manifest_path": manifest("bridge")},
            {"id": "top", "name": "top", "manifest_path": manifest("top")}
        ],
        "resolve": {"nodes": [
            {"id": "base", "deps": []},
            {"id": "consumer", "deps": [{"pkg": "base", "dep_kinds": [{"kind": "dev"}, {"kind": "build"}]}]},
            {"id": "other", "deps": []},
            {"id": "bridge", "deps": [{"pkg": "consumer"}]},
            {"id": "top", "deps": [{"pkg": "bridge"}]}
        ]}
    });
    let selected =
        Policy::affected_packages(&metadata, &root, &["crates/base/src/lib.rs"]).unwrap();
    assert_eq!(selected["packages"], json!(["base", "consumer", "top"]));
    assert_eq!(selected["wholeWorkspace"], false);
    let leaf =
        Policy::affected_packages(&metadata, &root, &["crates/consumer/src/lib.rs"]).unwrap();
    assert_eq!(leaf["packages"], json!(["consumer", "top"]));
    let independent =
        Policy::affected_packages(&metadata, &root, &["crates/other/src/lib.rs"]).unwrap();
    assert_eq!(independent["packages"], json!(["other"]));
    let commands = vec![
        "cargo clippy --workspace --all-targets -- -D warnings".to_owned(),
        "cargo.exe test -p other --test smoke".to_owned(),
        "cargo test -p consumer --test smoke".to_owned(),
    ];
    let (selected_commands, skipped) = Policy::narrow_cargo_commands(&commands, &selected);
    assert_eq!(
        selected_commands,
        [
            "cargo clippy -p base -p consumer -p top --all-targets -- -D warnings",
            "cargo test -p consumer --test smoke"
        ]
    );
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["status"], "skipped");
    let windows = vec!["cargo.exe clippy --workspace --all-targets".to_owned()];
    assert_eq!(
        Policy::narrow_cargo_commands(&windows, &selected).0,
        ["cargo.exe clippy -p base -p consumer -p top --all-targets"]
    );
    let mut draft = json!({"affectedPackages": selected});
    draft["draftMode"] = json!("narrow-v1");
    assert!(Policy::draft_command(
        "cargo test -p base --test smoke",
        &draft,
        false
    ));
    assert!(!Policy::draft_command(
        "cargo test -p consumer --test smoke",
        &draft,
        false
    ));
    assert!(!Policy::draft_command(
        "cargo test --workspace",
        &draft,
        false
    ));
    assert!(Policy::draft_command(
        "cargo.exe clippy --workspace",
        &draft,
        false
    ));
    for path in ["Cargo.toml", "tools/build.rs", "tools/codegen.rs"] {
        let all = Policy::affected_packages(&metadata, &root, &[path]).unwrap();
        assert_eq!(all["packages"], json!(["base", "consumer", "other", "top"]));
        assert_eq!(all["wholeWorkspace"], true);
        let (full_commands, full_skips) = Policy::narrow_cargo_commands(&commands, &all);
        assert_eq!(full_commands, commands);
        assert!(full_skips.is_empty());
    }
}

#[test]
fn affected_dependent_adds_its_area_test_without_adding_other_area_commands() {
    let mut config = levels();
    config["packageSelection"] = json!(true);
    config["preReview"] =
        json!({"always":[{"id":"clippy","cmd":"cargo clippy --workspace","timeoutSec":60}]});
    config["integration"]["areas"] = json!([
        {"paths": ["a/"], "cargo": ["base"], "e2e": [], "commands": ["cargo test -p base --lib", "cargo test -p base --test frozen"]},
        {"paths": ["b/"], "cargo": ["consumer"], "e2e": [], "commands": ["cargo test -p consumer --lib", "node check-b.mjs"]},
        {"paths": ["c/"], "cargo": ["other"], "e2e": [], "commands": ["cargo.exe test -p other --test unrelated", "cargo clippy --workspace"]}
    ]);
    let policy = parse_levels(&config);
    let tree = "0123456789012345678901234567890123456789";
    let mut plan = policy.package_plan(tree, &["a/src.rs"]).unwrap();
    plan["affectedPackages"] = json!({"packages": ["base", "consumer"], "wholeWorkspace": false, "reasons": [{"path": "a/src.rs", "package": "base"}, {"package": "consumer", "dependsOn": "base"}]});
    plan["affectedMode"] = json!(Policy::AFFECTED_MODE);
    let commands = policy.replay_package(tree, &plan).unwrap();
    assert!(commands.contains(&"cargo test -p consumer --lib".to_owned()));
    assert!(!commands.contains(&"node check-b.mjs".to_owned()));
    plan["draftMode"] = json!("narrow-v1");
    let draft = policy.replay_package(tree, &plan).unwrap();
    assert!(draft.contains(&"cargo test -p base --lib".to_owned()));
    assert!(!draft.contains(&"cargo test -p consumer --lib".to_owned()));
    let (landing, _) = policy.landing_timed_checks(&["a/src.rs"]).unwrap();
    assert_eq!(landing[0].cmd, "cargo clippy --workspace");
    plan["affectedPackages"] =
        json!({"wholeWorkspace": true, "metadataFallback": true, "packages": [], "reasons": []});
    assert_eq!(
        policy.replay_round_integration(tree, &plan, true).unwrap(),
        [
            "cargo test -p base --lib",
            "cargo test -p base --test frozen",
            "cargo clippy --workspace"
        ]
    );
    assert!(Policy::draft_command(
        "cargo test -p base --test named",
        &plan,
        true
    ));
    // Previously recorded drafts replay the selection that produced their receipts.
    plan["affectedMode"] = json!("dependents-v1");
    assert!(policy
        .replay_package(tree, &plan)
        .unwrap()
        .contains(&"cargo.exe test -p other --test unrelated".to_owned()));
    plan.as_object_mut().unwrap().remove("draftMode");
    assert!(policy
        .replay_round_integration(tree, &plan, true)
        .unwrap()
        .contains(&"cargo.exe test -p other --test unrelated".to_owned()));
    assert_eq!(
        policy.replay_round_integration(tree, &plan, false).unwrap(),
        policy.replay_package(tree, &plan).unwrap()
    );
}

fn rejects_at(pointer: &str, replacements: &[Value], error: &str) {
    let expected = format!("{CONFIG}.levels.{error}");
    for replacement in replacements {
        let mut value = named_levels();
        *value.pointer_mut(pointer).unwrap() = replacement.clone();
        let error = Policy::parse("base", "seed", "blob".into(), &value).unwrap_err();
        assert_eq!(error.0, expected, "{pointer}: {replacement}");
    }
}

fn assert_rows(
    policy: &Policy,
    phase: NamedPhase<'_>,
    paths: &[&str],
    expected: &[(&str, &str, u64)],
) {
    let selected = policy.resolve_named(phase, paths).unwrap();
    let actual: Vec<_> = selected
        .iter()
        .map(|row| (row.id.as_str(), row.cmd.as_str(), row.timeout_sec))
        .collect();
    assert_eq!(actual.as_slice(), expected);
}

#[test]
fn verify_names_is_a_strict_optional_array() {
    let mut raw = input(Path::new(env!("CARGO_MANIFEST_DIR")));
    assert!(args::parse(&raw).unwrap().verify_names.is_empty());
    raw["verifyNames"] = json!([]);
    assert!(args::parse(&raw).unwrap().verify_names.is_empty());
    raw["verifyNames"] = json!(["flow.explicit", "flow.owner-contract"]);
    assert_eq!(
        args::parse(&raw).unwrap().verify_names,
        ["flow.explicit", "flow.owner-contract"]
    );

    for invalid in [
        Value::Null,
        json!("flow.explicit"),
        json!({"cmd": "exit 0"}),
    ] {
        raw["verifyNames"] = invalid;
        assert_eq!(
            args::parse(&raw).unwrap_err(),
            "args.verifyNames: expected an array of check names"
        );
    }
    for invalid in [
        json!(true),
        json!(""),
        json!(" flow.explicit"),
        json!("-switch"),
        json!("flow/explicit"),
        json!("a".repeat(65)),
    ] {
        raw["verifyNames"] = json!([invalid]);
        assert_eq!(
            args::parse(&raw).unwrap_err(),
            "args.verifyNames: invalid check name at index 0"
        );
    }
    raw["verifyNames"] = json!(["flow.explicit", "flow.explicit"]);
    assert_eq!(
        args::parse(&raw).unwrap_err(),
        "args.verifyNames: duplicate check name at index 1"
    );
}

#[test]
fn rejects_nonliteral_templates_and_unsafe_targets() {
    rejects_at(
        "/namedChecks/templates/flow-test",
        &[
            Value::Null,
            json!("cargo test"),
            json!("{target}"),
            json!("cargo --test={target}"),
            json!("cargo '{target}'"),
            json!("cargo {target} {target}"),
            json!("cargo {other} {target}"),
            json!("cargo  {target}"),
            json!("cargo\t{target}"),
            json!("cargo {target}\n"),
            json!("cargo {target}\0"),
            json!("cargo {target} ; echo"),
            json!("cargo {target} $OPTIONS"),
            json!("cargo {target} %OPTIONS%"),
        ],
        "namedChecks.templates.flow-test: expected literal words and exactly one standalone {target} after the executable",
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/target",
        &[
            Value::Null,
            json!("-switch"),
            json!("one two"),
            json!("a/b"),
            json!("a;echo"),
            json!("é"),
        ],
        "namedChecks.checks.flow.pre-review.target: invalid target",
    );
}

#[test]
fn rejects_bad_named_checks_and_path_rules_before_selection() {
    rejects_at(
        "/namedChecks",
        &[Value::Null, json!([])],
        "namedChecks: expected an object",
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/template",
        &[json!("unknown")],
        r#"namedChecks.checks.flow.pre-review.template: unknown template "unknown""#,
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/timeoutSec",
        &[json!(0), json!(601), json!(1.5), json!("1")],
        "namedChecks.checks.flow.pre-review.timeoutSec: expected an integer from 1 to 600",
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/uses",
        &[json!(["review"])],
        "namedChecks.checks.flow.pre-review.uses: invalid entry at index 0",
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/uses",
        &[json!(["loop", "loop"])],
        "namedChecks.checks.flow.pre-review.uses: duplicate entry at index 1",
    );
    rejects_at(
        "/namedChecks/checks/flow.pre-review/uses",
        &[json!([])],
        "namedChecks.checks.flow.pre-review.uses: declare at least one phase",
    );
    rejects_at(
        "/pathChecks/0/paths",
        &[
            json!(["/src/file"]),
            json!(["src/../file"]),
            json!(["src/./file"]),
            json!(["src//file"]),
            json!([r"src\file"]),
            json!(["src/*"]),
            json!([".GiT/index"]),
        ],
        "pathChecks[0].paths: invalid entry at index 0",
    );
    rejects_at(
        "/pathChecks/0/paths",
        &[json!(["shared.rs", "shared.rs"])],
        "pathChecks[0].paths: duplicate entry at index 1",
    );
    rejects_at(
        "/pathChecks/0/loop",
        &[json!(["flow.shared", "flow.shared"])],
        "pathChecks[0].loop: duplicate entry at index 1",
    );
    rejects_at(
        "/pathChecks/0/loop",
        &[json!(["flow.missing"])],
        r#"pathChecks[0].loop: unknown named check "flow.missing""#,
    );
    rejects_at(
        "/pathChecks/0/loop",
        &[json!(["flow.private-e2e"])],
        r#"pathChecks[0].loop: named check "flow.private-e2e" is not enabled for loop"#,
    );
    rejects_at(
        "/pathChecks/0",
        &[json!({"paths": ["a/file"], "gap": ["flow.pre-review"]})],
        r#"pathChecks[0]: unexpected field "gap""#,
    );
    rejects_at(
        "/pathChecks/0",
        &[json!({"paths": ["a/file"]})],
        "pathChecks[0]: declare loop or land",
    );

    let mut value = named_levels();
    let mut duplicate = value["pathChecks"][0].clone();
    duplicate["paths"].as_array_mut().unwrap().reverse();
    value["pathChecks"].as_array_mut().unwrap().push(duplicate);
    assert_eq!(
        Policy::parse("base", "seed", "blob".into(), &value)
            .unwrap_err()
            .0,
        format!("{CONFIG}.levels.pathChecks[2]: duplicate path rule")
    );

    value.as_object_mut().unwrap().remove("namedChecks");
    assert_eq!(
        Policy::parse("base", "seed", "blob".into(), &value)
            .unwrap_err()
            .0,
        format!("{CONFIG}.levels.pathChecks: requires namedChecks")
    );
}

#[test]
fn resolves_by_phase_in_rule_order_without_command_deduplication() {
    let policy = parse_levels(&named_levels());
    let pre_review = format!("{FLOW_TEST} pre_review");
    let owner = format!("{FLOW_TEST} owner_answer_contract");
    let private_e2e = format!("{E2E} flow-private-checks");
    let paths = ["a/file", "z/src/deleted.rs", "z/src/deleted.rs"];
    let expected = [
        ("flow.pre-review", pre_review.as_str(), 1),
        ("flow.shared", owner.as_str(), 600),
        ("flow.owner-contract", owner.as_str(), 600),
    ];
    assert_rows(&policy, NamedPhase::Loop, &paths, &expected);
    assert_rows(
        &policy,
        NamedPhase::Loop,
        &["z/src/deleted.rs", "a/file"],
        &expected,
    );
    assert_rows(
        &policy,
        NamedPhase::Loop,
        &["a/file/child", "z/src-old/file", "Z/src/file", "z/src"],
        &[],
    );
    assert_rows(&policy, NamedPhase::Loop, &["shared.rs"], &expected[..2]);
    assert_rows(
        &policy,
        NamedPhase::Land,
        &paths,
        &[("flow.private-e2e", private_e2e.as_str(), 60)],
    );
    assert_rows(&policy, NamedPhase::Land, &["unmapped"], &[]);
    assert_rows(
        &policy,
        NamedPhase::Gap(&["flow.private-e2e", "flow.pre-review"]),
        &paths,
        &[
            ("flow.private-e2e", private_e2e.as_str(), 60),
            ("flow.pre-review", pre_review.as_str(), 1),
        ],
    );
    assert_rows(&policy, NamedPhase::Gap(&[]), &paths, &[]);

    for (names, expected) in [
        (
            &["flow.unknown"][..],
            r#"named gap checks: unknown named check "flow.unknown""#,
        ),
        (
            &["flow.shared"][..],
            r#"named gap checks: named check "flow.shared" is not enabled for gap"#,
        ),
        (
            &["flow.pre-review", "flow.pre-review"][..],
            "named gap checks: duplicate check name at index 1",
        ),
        (
            &["check:flow.pre-review"][..],
            "named gap checks: invalid check name at index 0",
        ),
    ] {
        let error = policy
            .resolve_named(NamedPhase::Gap(names), &paths)
            .unwrap_err();
        assert_eq!(error.0, expected);
    }
}

#[test]
fn admits_explicit_loop_names_and_replays_the_committed_binding() {
    let config = json!({"levels": named_levels()}).to_string();
    let fixture = Fixture::new(Some(&config));
    let trust = fixture.git.rev("HEAD").unwrap();
    let mut raw = fixture.input();
    let plain = args::parse(&raw).unwrap();
    let (plain_policy, plain_plan) =
        Policy::admit(&fixture.git, &trust, &trust, &plain, &fixture.paths)
            .unwrap()
            .unwrap();
    assert!(plain_policy.pin().get("verifyNames").is_none());

    raw["verifyNames"] = json!(["flow.owner-contract", "flow.explicit"]);
    let args = args::parse(&raw).unwrap();
    fixture.write_policy("not committed JSON");
    let (policy, plan) = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths)
        .unwrap()
        .unwrap();
    assert_eq!(plan.to_json(), plain_plan.to_json());
    let mut expected_pin = plain_policy.pin();
    expected_pin["verifyNames"] = raw["verifyNames"].clone();
    assert_eq!(policy.pin(), expected_pin);
    let run = json!({
        "verificationMode": MODE,
        "verificationPolicy": policy.pin(),
        "verificationPlan": plan.to_json()
    });
    let (replayed, _) = Policy::from_run(&fixture.git, &trust, &trust, &run, &args, &fixture.paths)
        .unwrap()
        .unwrap();

    let pre_review = format!("{FLOW_TEST} pre_review");
    let owner = format!("{FLOW_TEST} owner_answer_contract");
    let explicit = format!("{FLOW_TEST} round_limit_owner");
    assert_rows(
        &replayed,
        NamedPhase::Loop,
        &["a/file", "z/src/deleted.rs"],
        &[
            ("flow.pre-review", pre_review.as_str(), 1),
            ("flow.shared", owner.as_str(), 600),
            ("flow.owner-contract", owner.as_str(), 600),
            ("flow.explicit", explicit.as_str(), 20),
        ],
    );
    assert_rows(
        &replayed,
        NamedPhase::Loop,
        &[],
        &[
            ("flow.owner-contract", owner.as_str(), 600),
            ("flow.explicit", explicit.as_str(), 20),
        ],
    );
    assert_rows(&replayed, NamedPhase::Land, &[], &[]);
    assert_rows(&replayed, NamedPhase::Gap(&[]), &[], &[]);

    let mut altered = run.clone();
    altered["verificationPolicy"]["verifyNames"] = json!(["flow.explicit", "flow.owner-contract"]);
    for (record, replay_args) in [(&altered, &args), (&run, &plain)] {
        let error = Policy::from_run(
            &fixture.git,
            &trust,
            &trust,
            record,
            replay_args,
            &fixture.paths,
        )
        .unwrap_err();
        assert_eq!(
            error.0,
            format!(
                "The pinned {MODE} verification policy or package plan is missing or differs from {CONFIG} at {trust}."
            )
        );
    }

    let seed = fixture.commit(true);
    let blob = policy.pin()["blob"].as_str().unwrap().to_string();
    let error = Policy::admit(&fixture.git, &trust, &seed, &args, &fixture.paths).unwrap_err();
    assert_eq!(
        error.0,
        format!(
            "The seed {seed} must carry {CONFIG} blob {blob} from the trusted base {trust}. Start with a seed that carries the admitted policy."
        )
    );
}

#[test]
fn refuses_unknown_wrong_phase_and_managed_command_inputs() {
    let config = json!({"levels": named_levels()}).to_string();
    let fixture = Fixture::new(Some(&config));
    let trust = fixture.git.rev("HEAD").unwrap();
    let mut raw = fixture.input();
    for (name, expected) in [
        (
            "flow.unknown",
            r#"args.verifyNames: unknown named check "flow.unknown""#,
        ),
        (
            "flow.private-e2e",
            r#"args.verifyNames: named check "flow.private-e2e" is not enabled for loop"#,
        ),
    ] {
        raw["verifyNames"] = json!([name]);
        let args = args::parse(&raw).unwrap();
        let error = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths).unwrap_err();
        assert_eq!(error.0, expected);
    }

    raw["verify"] = json!(["exit 71"]);
    let args = args::parse(&raw).unwrap();
    let error = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths).unwrap_err();
    assert_eq!(
        error.0,
        format!(
            "args.verify cannot contain commands under {CONFIG}.levels. Commit verification commands to the trusted policy."
        )
    );
}

#[test]
fn legacy_admission_and_replay_do_not_ignore_explicit_names() {
    for config in [None, Some(r#"{"verify":["exit 0"]}"#)] {
        let fixture = Fixture::new(config);
        let trust = fixture.git.rev("HEAD").unwrap();
        let mut raw = fixture.input();
        raw["verify"] = json!(["exit 0"]);

        for names in [None, Some(json!([])), Some(json!(["flow.explicit"]))] {
            let requested = names.as_ref().is_some_and(|names| names != &json!([]));
            if let Some(names) = names {
                raw["verifyNames"] = names;
            }
            let args = args::parse(&raw).unwrap();
            assert_eq!(args.verify, ["exit 0"]);
            let admitted = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths);
            let old = json!({});
            let legacy = json!({"verificationMode": "legacy"});
            let replay =
                |run| Policy::from_run(&fixture.git, &trust, &trust, run, &args, &fixture.paths);
            for result in [admitted, replay(&old), replay(&legacy)] {
                if requested {
                    assert_eq!(
                        result.unwrap_err().0,
                        format!("args.verifyNames requires {CONFIG}.levels.")
                    );
                } else {
                    assert!(result.unwrap().is_none());
                }
            }
        }
    }

    let policy = parse_levels(&levels());
    assert!(policy.pin().get("verifyNames").is_none());
    assert_rows(&policy, NamedPhase::Loop, &["a/file"], &[]);
    assert_rows(&policy, NamedPhase::Land, &["a/file"], &[]);
}

#[test]
fn committed_named_objects_reject_escaped_duplicate_fields() {
    let config = json!({"levels": named_levels()}).to_string();
    let duplicate = config.replacen(
        r#""flow-test":"#,
        r#""\u0066low-test":"ignored","flow-test":"#,
        1,
    );
    assert_ne!(config, duplicate);
    let fixture = Fixture::new(Some(&duplicate));
    let trust = fixture.git.rev("HEAD").unwrap();
    let args = args::parse(&fixture.input()).unwrap();
    let error = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths).unwrap_err();
    assert_eq!(
        error.0,
        format!(r#"{CONFIG}: duplicate field "flow-test" in the committed policy."#)
    );
}

#[test]
fn a_levels_plan_pins_its_environment_template_and_may_use_any_check_lane() {
    let template = json!({"LANE_TARGET": "{cache}/target", "LANE_FIXED": "fixed"});
    let config = json!({"levels": levels(), "env": template}).to_string();
    let fixture = Fixture::new(Some(&config));
    let trust = fixture.git.rev("HEAD").unwrap();
    let args = args::parse(&fixture.input()).unwrap();
    let (policy, plan) = Policy::admit(&fixture.git, &trust, &trust, &args, &fixture.paths)
        .unwrap()
        .unwrap();

    // Without the pinned template a check batch must ask for the first lane and its legacy paths.
    assert!(!plan.requires_legacy_check_paths());
    let pin = plan.to_json();
    assert_eq!(pin["checkEnvTemplate"], template);
    assert_eq!(pin["env"]["LANE_FIXED"], "fixed");
    assert_ne!(pin["env"]["LANE_TARGET"], template["LANE_TARGET"]);

    let run = json!({
        "verificationMode": MODE,
        "verificationPolicy": policy.pin(),
        "verificationPlan": pin
    });
    let replay = |run| Policy::from_run(&fixture.git, &trust, &trust, run, &args, &fixture.paths);
    let (_, resumed) = replay(&run).unwrap().unwrap();
    assert!(!resumed.requires_legacy_check_paths());
    assert_eq!(resumed.to_json(), run["verificationPlan"]);

    // A run pinned by a build that did not retain the template resumes and stays on the first lane.
    let mut earlier = run.clone();
    earlier["verificationPlan"]
        .as_object_mut()
        .unwrap()
        .remove("checkEnvTemplate");
    let (_, legacy) = replay(&earlier).unwrap().unwrap();
    assert!(legacy.requires_legacy_check_paths());
    assert_eq!(legacy.to_json(), earlier["verificationPlan"]);
}
