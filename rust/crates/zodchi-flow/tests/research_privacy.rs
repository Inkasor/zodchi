use serde_json::json;
use zodchi_flow_engine::{
    checks,
    input_common::Scrubber,
    review_source::{self, File},
};

#[test]
fn review_receipt_keeps_the_public_line_and_locates_the_blocked_line() {
    let path = "src/drawing.rs";
    let dummy = format!("{:032x}", rand::random::<u128>());
    let diff = format!(
        "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -7 +12 @@\n\
         -// Synthetic fixture: https://fixture:{dummy}@example.test/drawing\n\
         +request.header(\"X-Drawing-Secret\", \"dummy {dummy}\");"
    );
    let scrubber = Scrubber::with_private_words("");
    let (public, receipt) = review_source::screen(
        &diff,
        &[File {
            path,
            regular: true,
        }],
        &scrubber,
        &[],
    );
    assert!(public.contains(r#"+request.header("X-Drawing-Secret", "[literal withheld]");"#));
    assert!(public.lines().any(|line| line == checks::WITHHELD_LINE));
    assert!(!public.contains(&dummy));
    assert_eq!(
        receipt,
        vec![
            json!({
                "stage":"diff screening", "file":path, "diffLine":5, "fileSide":"base", "fileLine":7,
                "reason":"credential", "scope":"line",
            }),
            json!({
                "stage":"diff screening", "file":path, "diffLine":6, "fileSide":"candidate", "fileLine":12,
                "reason":"credential", "scope":"literal",
            }),
        ]
    );
}

#[test]
fn review_receipt_screens_the_path_and_preserves_candidate_coordinates() {
    let name = "fixtureinternalword";
    let path = format!("src/{name}.rs");
    let diff = format!(
        "diff --git a/{path} b/{path}\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +9 @@\n+// {name}"
    );
    let scrubber = Scrubber::with_private_words(name);
    let (public, receipt) = review_source::screen(
        &diff,
        &[File {
            path: &path,
            regular: true,
        }],
        &scrubber,
        &[],
    );
    assert!(!public.contains(name));
    assert!(!json!(receipt).to_string().contains(name));
    assert_eq!(receipt.len(), 3);
    assert!(receipt[0]["fileLine"].is_null());
    assert_eq!(receipt[2]["fileSide"], "candidate");
    assert_eq!(receipt[2]["fileLine"], 9);
    assert_eq!(receipt[2]["reason"], "private-word");
}
