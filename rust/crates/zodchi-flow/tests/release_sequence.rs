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
    assert_eq!(exit.result["steps"][1]["workflows"], json!([101, 102]));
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
