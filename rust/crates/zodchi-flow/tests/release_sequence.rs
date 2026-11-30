use serde_json::{json, Value};
use std::{fs, path::PathBuf};

struct ArgsFile(PathBuf);

impl ArgsFile {
    fn new(args: &Value) -> Self {
        let file = std::env::temp_dir().join(format!(
            "release-sequence-{}.json",
            zodchi_flow::journal::new_run_id()
        ));
        fs::write(&file, args.to_string()).unwrap();
        Self(file)
    }

    fn preview(&self) -> zodchi_core::util::Result<zodchi_flow::Exit> {
        zodchi_flow::cli(&[
            "release-sequence".into(),
            "--args".into(),
            self.0.to_str().unwrap().into(),
            "--dry-run".into(),
        ])
    }
}

impl Drop for ArgsFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn catalog_entry() -> Value {
    zodchi_flow::cli(&["release-sequence".into(), "--help".into()])
        .unwrap()
        .result
}

fn example() -> Value {
    let mut example = catalog_entry()["example"].clone();
    // This checkout does not need to exist. Preview should make no process calls.
    example["repo"] = json!(std::env::temp_dir().join(zodchi_flow::journal::new_run_id()));
    example
}

#[test]
fn normal_cli_lists_and_previews_the_release_sequence() {
    assert_eq!(
        catalog_entry()["stages"]["labels"],
        json!([
            "pull-request",
            "review-and-ci",
            "merge",
            "release-verification",
            "tag",
            "publication",
            "installation",
        ])
    );
    let args = example();
    let exit = ArgsFile::new(&args).preview().unwrap();
    assert_eq!(exit.code, 0);
    assert_eq!(exit.result["status"], "planned");
    assert_eq!(exit.result["steps"][1]["workflows"], json!([101]));
    assert_eq!(
        exit.result["steps"][1]["jobs"]["101"],
        json!([
            "test (macos-latest)",
            "test (ubuntu-latest)",
            "test (windows-latest)"
        ])
    );
    assert_eq!(
        exit.result["steps"][2]["treeFrom"],
        args["releasePlan"]["reviewedSha"]
    );
    assert_eq!(exit.result["steps"][4]["tag"], "v1.2.3");
    assert_eq!(exit.result["steps"][6]["expectedVersion"], "1.2.3");
    assert_eq!(exit.result["argsSha256"].as_str().unwrap().len(), 64);
}

#[test]
fn preview_refuses_unapproved_or_unpinned_targets() {
    for (pointer, value) in [
        ("/releasePlan/approved", json!(false)),
        ("/releasePlan/prCiWorkflows", json!([101, 101])),
        ("/releasePlan/prCiWorkflows", json!([])),
        ("/releasePlan/prCiWorkflows", json!([101, 0])),
        ("/releasePlan/prCiJobs", json!({"999": ["check"]})),
        ("/releasePlan/prCiJobs", json!({"101": ["check", "check"]})),
        ("/releasePlan/prCiJobs", json!({"101": []})),
        ("/releasePlan/reviewedSha", json!("HEAD")),
        ("/releasePlan/version", json!("v1.2.3")),
        ("/releasePlan/sourceRef", json!("refs/heads/../release")),
        (
            "/releasePlan/assets",
            json!(["zodchi-linux-x64", "../wrong.gz"]),
        ),
    ] {
        let mut args = example();
        *args.pointer_mut(pointer).unwrap() = value;
        assert!(ArgsFile::new(&args).preview().is_err(), "{pointer}");
    }
}

#[test]
fn preview_keeps_workflow_order_and_supports_whole_workflow_gates() {
    let mut args = example();
    args["releasePlan"]["prCiWorkflows"] = json!([102, 101, 104]);
    args["releasePlan"]
        .as_object_mut()
        .unwrap()
        .remove("prCiJobs");
    let result = ArgsFile::new(&args).preview().unwrap().result;
    assert_eq!(result["steps"][1]["workflows"], json!([102, 101, 104]));
    assert_eq!(result["steps"][1]["jobs"], json!({}));
}
