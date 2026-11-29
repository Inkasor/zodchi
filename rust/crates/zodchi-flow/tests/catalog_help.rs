use serde_json::{Value, json};
use std::collections::BTreeSet;
use zodchi_flow_engine::{Exit, catalog::SHIPPED, git::Git};

const PACKAGE_ARGS: &str = include_str!("../../zodchi-flow-engine/src/args.rs");
const PACKAGE_START: &str = include_str!("../../zodchi-flow-code-package/src/code_package.rs");
const BRANCH_REVIEW: &str = include_str!("../../zodchi-flow-branch-review/src/branch_review.rs");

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
    let catalog: Value = serde_json::from_str(SHIPPED).unwrap();
    let entry = catalog["workflows"]
        .as_array()
        .expect("workflow catalog")
        .iter()
        .find(|entry| entry["name"] == workflow)
        .unwrap_or_else(|| panic!("{workflow} is missing from the catalog"));
    assert_eq!(&result.result, entry);
    result.result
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
