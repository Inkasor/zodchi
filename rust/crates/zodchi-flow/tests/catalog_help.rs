use serde_json::{json, Value};
use std::collections::BTreeSet;
use zodchi_flow_engine::{catalog, git::Git, stages, Exit};

const PACKAGE_ARGS: &str = include_str!("../../zodchi-flow-engine/src/args.rs");
const PACKAGE_START: &str =
    include_str!("../../zodchi-flow-code-package/src/code_package/launch.rs");
const BRANCH_REVIEW: &str = include_str!("../../zodchi-flow-branch-review/src/branch_review.rs");
const RESEARCH: &str = include_str!("../../zodchi-flow-research/src/research.rs");
const DESIGN_BRIEF: &str = include_str!("../../zodchi-flow-design-brief/src/design_brief.rs");
const VERIFY: &str = include_str!("../../zodchi-flow-engine/src/verify.rs");
const WORKSPACE_AUDIT: &str =
    include_str!("../../zodchi-flow-workspace-audit/src/workspace_audit.rs");
const INCIDENT_TRIAGE: &str =
    include_str!("../../zodchi-flow-incident-triage/src/incident_triage.rs");
const OPS_SCRIPT: &str = include_str!("../../zodchi-flow-ops-script/src/ops_script.rs");
const ACCEPTANCE: &str = include_str!("../../zodchi-flow-acceptance/src/acceptance/plan.rs");

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let (_, tail) = source
        .split_once(start)
        .unwrap_or_else(|| panic!("validator inventory is missing {start:?}"));
    let (body, _) = tail
        .split_once(end)
        .unwrap_or_else(|| panic!("validator inventory is missing {end:?}"));
    body
}

fn array_names(source: &str) -> impl Iterator<Item = &str> {
    source
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| {
            item.strip_prefix('"')
                .and_then(|item| item.strip_suffix('"'))
                .unwrap_or_else(|| panic!("expected a validator field name, got {item:?}"))
        })
}

fn help(workflow: &str) -> Value {
    let result = zodchi_flow::cli(&[workflow.into(), "--help".into()]).unwrap();
    assert_eq!(result.code, 0, "{workflow} help");
    let catalog = catalog::shipped_help();
    let entry = catalog["workflows"]
        .as_array()
        .expect("workflow catalog")
        .iter()
        .find(|entry| entry["name"] == workflow)
        .unwrap_or_else(|| panic!("{workflow} is missing from the catalog"));
    assert_eq!(&result.result, entry);
    result.result
}

#[test]
fn detailed_help_matches_workflow_input_inventories() {
    // Read the actual top-level guards. Verify's guard is for overrides only,
    // and remote is an explicit compatibility refusal in ops-script.
    let guard = |source, start| {
        between(
            between(source, start, ".contains(&key.as_str())"),
            "![",
            "]",
        )
    };
    let common = between(ACCEPTANCE, "let common = [", "];");
    let extras = between(
        ACCEPTANCE,
        "let extras: &[&str] = if workflow == RELEASE {",
        "let allowed:",
    );
    let candidate = between(extras, "} else if workflow == CANDIDATE {", "} else {");
    let release = extras.split_once("} else if").unwrap().0;
    for (name, fields, additional) in [
        ("research", guard(RESEARCH, "fn prepare("), ""),
        ("design-brief", guard(DESIGN_BRIEF, "fn prepare("), ""),
        ("verify", guard(VERIFY, "fn for_commit("), ""),
        ("workspace-audit", guard(WORKSPACE_AUDIT, "fn prepare("), ""),
        ("incident-triage", guard(INCIDENT_TRIAGE, "fn prepare("), ""),
        ("ops-script", guard(OPS_SCRIPT, "fn parse_mode("), ""),
        (
            "candidate-acceptance",
            common,
            between(candidate, "&[", "]"),
        ),
        ("release-acceptance", common, between(release, "&[", "]")),
        ("player-acceptance", common, ""),
    ] {
        let entry = help(name);
        let documented = documented_names(&entry);
        let accepted: BTreeSet<_> = array_names(fields)
            .chain(array_names(additional))
            .filter(|field| (name, *field) != ("ops-script", "remote"))
            .collect();
        assert_eq!(documented, accepted, "{name}");
        for required in entry["required"].as_array().unwrap() {
            let required = required.as_str().unwrap();
            let mut path = required.split('.');
            let top = path.next().unwrap();
            if name == "verify" {
                assert!(entry["positionals"][top].is_string());
            } else {
                assert!(documented.contains(top), "{name}: {required}");
            }
            let example = path.fold(&entry["example"][top], |value, part| &value[part]);
            assert!(!example.is_null(), "{name}: example missing {required}");
        }
        assert_eq!(
            entry["answerForms"].as_array().unwrap().is_empty(),
            matches!(
                name,
                "verify"
                    | "incident-triage"
                    | "candidate-acceptance"
                    | "release-acceptance"
                    | "player-acceptance"
            ),
            "{name}"
        );
        let args = if name == "verify" {
            assert_eq!(
                entry["commands"]["start"],
                "zodchi flow verify <commit-or-ref> [--repo <dir>] [--args <file.json>] [--only checks|verify] [--detach]"
            );
            assert!(!zodchi_flow::starts_run(&[
                "verify".into(),
                "--args".into(),
                "args.json".into()
            ]));
            vec![
                "verify",
                "HEAD",
                "--repo",
                ".",
                "--args",
                "args.json",
                "--only",
                "checks",
                "--detach",
            ]
        } else {
            let command = entry["commands"]["start"].as_str().unwrap();
            command.split_whitespace().skip(2).collect()
        };
        assert!(
            zodchi_flow::starts_run(&args.into_iter().map(String::from).collect::<Vec<_>>()),
            "{name} start"
        );
    }
}

#[test]
fn detailed_help_stages_follow_engine_coverage() {
    let catalog = catalog::shipped_help();
    for entry in catalog["workflows"].as_array().unwrap() {
        let name = entry["name"].as_str().unwrap();
        if entry.get("commands").is_none() {
            assert!(entry.get("stages").is_none(), "{name}");
            continue;
        }
        let stages = &help(name)["stages"];
        if let Some(labels) = stages::declared_labels(name) {
            assert_eq!(*stages, json!({"coverage": "declared", "labels": labels}));
        } else {
            assert_eq!(stages["coverage"], "generic", "{name}");
            assert!(stages.get("labels").is_none(), "{name}");
            assert!(stages["description"].is_string(), "{name}");
            let derived = stages::public_stage(name, "recorded step 12.3").unwrap();
            assert_eq!(
                (derived.name, derived.round, derived.attempt),
                ("recorded step", Some(12), Some(3))
            );
        }
    }
}

fn documented_names(entry: &Value) -> BTreeSet<&str> {
    entry["inputs"]
        .as_object()
        .unwrap_or_else(|| panic!("{} needs a help inputs object", entry["name"]))
        .keys()
        .map(String::as_str)
        .collect()
}

fn unexpected_gate(_: &Git, _: &str, _: &str) -> zodchi_core::util::Result<()> {
    panic!("a field-name probe must stop before repository validation")
}

fn assert_refusal(exit: Exit, expected: &str, field: &str) {
    assert_eq!(exit.code, 2, "{field}: {}", exit.result);
    assert_eq!(exit.result["refused"], expected, "field {field}");
}

#[test]
fn code_package_help_matches_validator() {
    let entry = help("code-package");
    let documented = documented_names(&entry);
    // Read the private inventory and the launch-only fields stripped before
    // parsing. The UNSUPPORTED entries are compatibility refusals.
    let supported = between(PACKAGE_ARGS, "const SUPPORTED: &[&str] = &[", "];");
    let preparse = between(
        PACKAGE_START,
        "pub(crate) fn start_run(",
        "args::parse(&package_args)",
    );
    let launch_fields = preparse
        .split(".remove(\"")
        .skip(1)
        .map(|call| call.split_once("\")").expect("literal launch field").0);
    let accepted: BTreeSet<_> = array_names(supported).chain(launch_fields).collect();
    assert_eq!(documented, accepted);

    // Probe the real start gate without any repo, credentials or model calls.
    // Known names advance to the first required-value check.
    let probe = |field: &str| {
        zodchi_flow_code_package::dry_run(&json!({ (field): null }), unexpected_gate).unwrap()
    };
    for field in documented {
        assert_refusal(probe(field), "code-package needs args.label", field);
    }
    assert_refusal(
        probe("unknownHelpProbe"),
        "args.unknownHelpProbe is not an option of zodchi flow code-package v1",
        "unknownHelpProbe",
    );
}

#[test]
fn branch_review_help_matches_validator() {
    let entry = help("branch-review");
    let documented = documented_names(&entry);
    // The allowlist is private to prepare(). Read that guard's inventory so
    // a newly accepted name fails even if help has no example for it yet.
    let guard = between(
        BRANCH_REVIEW,
        "fields.keys().find(|key|",
        ".contains(&key.as_str())",
    );
    let accepted: BTreeSet<_> = array_names(between(guard, "![", "]")).collect();
    assert_eq!(documented, accepted);

    let probe = |field: &str| {
        zodchi_flow_branch_review::start(&json!({ (field): null }), None, unexpected_gate).unwrap()
    };
    for field in documented {
        assert_refusal(
            probe(field),
            "branch-review needs a short args.label.",
            field,
        );
    }
    assert_refusal(
        probe("unknownHelpProbe"),
        "Unknown branch-review argument: unknownHelpProbe",
        "unknownHelpProbe",
    );
}

fn cli_args(words: &[&str]) -> Vec<String> {
    words.iter().copied().map(String::from).collect()
}

#[test]
fn control_help_uses_the_public_command_forms() {
    let reply_note = concat!(
        "\nFor a code-package review-gap reply, --context requires ",
        "an 'attach context or verification' decision in the answer file.",
    );
    for (name, required) in [
        ("status", &["--short [--json]", "--handoff [--text]"][..]),
        (
            "wait",
            &[
                "--all [--repo <directory>]",
                "--on stage",
                "--after <cursor|start>",
            ],
        ),
        ("runs", &["--active", "--live", "--repo", "--short"]),
        ("attention", &["--repo", "--short", "--json"]),
        ("guide", &["--repo", "--json"]),
        ("cancel", &["--reason <text>"]),
        ("close", &["--reason <text>"]),
        (
            "cleanup",
            &[
                "--apply",
                "--retention-days",
                "--retention-hours",
                "--claims",
            ],
        ),
        (
            "integrate",
            &[
                "--onto <ref>",
                "--from <commit>",
                "--check <command>",
                "--status <ref>",
                "--enqueue <run-id> --onto refs/heads/<branch>",
                "--queue-status refs/heads/<branch>",
                "--drain refs/heads/<branch>",
                "--skip <run-id>",
                "--replace <run-id> --with <approved-run-id>",
                "--withdraw <run-id>",
            ],
        ),
        (
            "land",
            &[
                "--expect <commit>",
                "--onto refs/heads/<branch> --tip <commit>",
            ],
        ),
        (
            "wave",
            &[
                "validate <plan>",
                "retry <wave-id> --final",
                "amend <wave-id> --args <file.json> --expert",
                "accept <wave-id> --reason <text>",
                "skip <wave-id>",
            ],
        ),
        ("budget", &["--add-calls <n>", "--add-minutes <n>"]),
        ("remark", &["--file <text>"]),
        (
            "reply",
            &[
                "--file <text>",
                "--answered 1,2|all",
                "--no-new-decisions",
                "--allow-files",
                "zodchi flow reply <run-id> --file <text> [--context <path> ...]",
            ],
        ),
        ("apply", &["<run-id>"]),
        ("list", &["--repo <directory>"]),
    ] {
        let prefix = format!("zodchi flow {name} ");
        for flag in ["-h", "--help"] {
            let args = cli_args(&[name, flag]);
            let (exit, text) = zodchi_flow::terminal_cli(&args).unwrap();
            assert_eq!(exit.code, 0, "{name} {flag}");
            assert!(text.is_none());
            assert!(!zodchi_flow::starts_run(&args));
            let usage = exit.result["usage"].as_str().unwrap();
            assert!(usage.starts_with(&format!("Usage: {prefix}")));
            let forms = if name == "reply" {
                usage.strip_suffix(reply_note).expect("reply context note")
            } else {
                usage
            };
            assert!(forms.lines().all(|line| line.contains(prefix.as_str())));
            for form in required {
                assert!(forms.contains(*form), "{name} help is missing {form}");
            }
        }
    }
    let usage = zodchi_flow::usage();
    let reply = usage["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|command| command["name"] == "reply")
        .unwrap();
    assert!(reply["flags"]
        .as_array()
        .unwrap()
        .contains(&json!({ "name": "--context", "valueKind": "repo-path" })));
}

#[test]
fn wave_help_can_target_a_subcommand() {
    let long = zodchi_flow::cli(&cli_args(&["wave", "retry", "--help"])).unwrap();
    let short = zodchi_flow::cli(&cli_args(&["wave", "retry", "-h"])).unwrap();
    assert_eq!((long.code, short.code), (0, 0));
    assert_eq!(long.result, short.result);
    let usage = long.result["usage"].as_str().unwrap();
    assert!(usage.contains("retry <wave-id> <node> --reason <text>"));
    assert!(usage.contains("retry <wave-id> --final"));
    assert!(usage
        .lines()
        .all(|line| line.contains("zodchi flow wave retry ")));

    let run = zodchi_flow::cli(&cli_args(&["wave", "run", "--help"])).unwrap();
    assert_eq!(run.code, 0);
    assert_eq!(
        run.result["usage"],
        "Usage: zodchi flow wave run <plan> [--detach]"
    );
}

#[test]
fn help_preserves_workflow_catalog_and_parser_errors() {
    let listed = zodchi_flow::cli(&cli_args(&["list"])).unwrap();
    assert_eq!(listed.code, 0);
    for flag in ["-h", "--help"] {
        let root = zodchi_flow::cli(&cli_args(&[flag])).unwrap();
        assert_eq!(root.code, 0);
        assert_eq!(root.result["catalog"], listed.result);
        for workflow in ["code-package", "verify"] {
            let args = cli_args(&[workflow, flag]);
            assert!(!zodchi_flow::starts_run(&args));
            let exit = zodchi_flow::cli(&args).unwrap();
            assert_eq!(exit.code, 0);
            assert_eq!(exit.result, help(workflow));
        }
    }
    assert!(help("verify")["positionals"]["commit-or-ref"].is_string());

    for (args, expected) in [
        (
            &["unknown-workflow", "-h"][..],
            "No workflow \"unknown-workflow\"",
        ),
        (&["wave", "unknown", "--help"][..], "Usage: zodchi flow"),
        (
            &["wait", "--timeout-min", "--help"][..],
            "--timeout-min needs a finite",
        ),
        (&["list", "--bad"][..], "No workflow \"list\""),
    ] {
        let error = zodchi_flow::cli(&cli_args(args))
            .err()
            .expect("invalid call");
        assert!(error.0.starts_with(expected), "{args:?}: {}", error.0);
    }
}
