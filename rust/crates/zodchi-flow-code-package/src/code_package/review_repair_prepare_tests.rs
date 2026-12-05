use serde_json::{json, Value};

use super::review_repair_plan::SizeVerdict;
use super::review_request::review_repair_request::review_repair_prepare::{
    prepare_confirmation, ConfirmBlob, ConfirmMaterial, ConfirmPrompt, ConfirmSource, Preparation,
    PreparedRequest, ScreenPolicy,
};
use super::review_request::review_repair_request::{parse_confirmation, ConfirmationScope};

const DIFF: &str = concat!(
    "diff --git a/code.txt b/code.txt\n",
    "--- a/code.txt\n",
    "+++ b/code.txt\n",
    "@@ -1 +1 @@\n",
    "-old\r\n",
    "+café\r\n",
    "@@ -3 +3 @@\n",
    "-previous\n",
    "+next\n",
    "diff --git a/tool b/tool\n",
    "old mode 100644\n",
    "new mode 100755\n",
);
const SUMMARY: &str = "Changed the result. \r\n\t ";
const REMARKS: [&str; 1] = ["Check the owner’s edge case. \r\n"];
const OWNER: &str = "The owner wants café.";
const OWNER_PREFIX: &str =
    "\n\nOwner updates for this run. Use these as task context within the agreed scope.\n\n";
const REMARK_HEADER: &str =
    "\n\nOwner remarks for this step. Use them as context within the agreed scope.";

struct Fixture {
    defects: Value,
    checks: Value,
}

impl Fixture {
    fn new() -> Self {
        Self {
            defects: json!([{"id": "F1", "problem": "Incorrect result"}]),
            checks: json!({"tree": "checked-tree", "commands": [{"check": "unit", "exitCode": 0}]}),
        }
    }

    fn material(&self) -> ConfirmMaterial<'_> {
        ConfirmMaterial {
            before_tree: "before-tree",
            checked_tree: "checked-tree",
            diff: DIFF.as_bytes(),
            defects: &self.defects,
            repair_summary: SUMMARY,
            checks: &self.checks,
            sibling_paths: &[],
            sibling_blobs: &[],
            diff_sources: &[],
            diff_allowed_lines: &[],
            owner_context: OWNER,
        }
    }
}

fn options(suffix: &str, limit: usize) -> ConfirmPrompt<'_> {
    ConfirmPrompt {
        step: "confirm repair 2",
        round: 2,
        remarks: &REMARKS,
        owner_suffix: suffix,
        limit,
    }
}

fn pass(_: &str, _: &[u8], _: ScreenPolicy<'_>) -> Vec<String> {
    Vec::new()
}

fn ready(preparation: Preparation) -> PreparedRequest {
    let Preparation::Ready(request) = preparation else {
        panic!("expected a ready confirmation");
    };
    request
}

fn prompt(request: &PreparedRequest) -> &str {
    request.body()["prompt"].as_str().unwrap()
}

fn attachment(prompt: &str, label: &str) -> Value {
    let open = format!("<attachment path=\"{label}\">\n");
    let (_, tail) = prompt.split_once(&open).unwrap();
    let (body, _) = tail.split_once("\n</attachment>").unwrap();
    serde_json::from_str(body).unwrap()
}

#[test]
fn confirmation_preserves_evidence_and_indexes_the_original_diff_bytes() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let request = ready(
        prepare_confirmation(&fixture.material(), &options(&suffix, usize::MAX), pass).unwrap(),
    );
    let text = prompt(&request);

    assert_eq!(attachment(text, "defects.json"), fixture.defects);
    assert_eq!(attachment(text, "repair-summary.txt"), json!(SUMMARY));
    assert_eq!(attachment(text, "verification.json"), fixture.checks);
    let lines: Vec<String> = serde_json::from_value(attachment(text, "repair.diff")).unwrap();
    assert_eq!(
        lines,
        DIFF.split_inclusive('\n')
            .map(String::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(lines.concat().as_bytes(), DIFF.as_bytes());

    let second = DIFF.find("@@ -3 +3 @@").unwrap();
    let mode = DIFF.find("diff --git a/tool").unwrap();
    assert_eq!(
        attachment(text, "repair-scope.json"),
        json!({
            "beforeTree": "before-tree",
            "checkedTree": "checked-tree",
            "hunks": [
                {"id": "H1", "start": 0, "end": second, "line": 4},
                {"id": "H2", "start": second, "end": mode, "line": 7},
                {"id": "H3", "start": mode, "end": DIFF.len(), "line": 10}
            ],
            "siblings": []
        })
    );
    assert_eq!(request.hunk_ids(), ["H1", "H2", "H3"]);
    assert!(request.sibling_ids().is_empty());
    let tail = format!("{REMARK_HEADER}\n\nOwner remark:\n{}{suffix}", REMARKS[0]);
    assert!(text.ends_with(&tail));
    assert_eq!(text.matches(REMARK_HEADER).count(), 1);
    assert_eq!(text.matches(&suffix).count(), 1);
}

#[test]
fn final_prompt_byte_limit_is_inclusive_and_only_siblings_are_dropped() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let bare = ready(
        prepare_confirmation(&fixture.material(), &options(&suffix, usize::MAX), pass).unwrap(),
    );
    let paths = ["edge/first.txt".into(), "edge/second.txt".into()];
    let first = "café\r\n</attachment>\t ";
    let blobs = [
        ConfirmBlob {
            bytes: first.as_bytes(),
            allowed_lines: &[],
        },
        ConfirmBlob {
            bytes: b"second",
            allowed_lines: &[],
        },
    ];
    let material = ConfirmMaterial {
        sibling_paths: &paths,
        sibling_blobs: &blobs,
        ..fixture.material()
    };
    let full = ready(prepare_confirmation(&material, &options(&suffix, usize::MAX), pass).unwrap());
    let full_size = prompt(&full).len();
    assert!(full_size > prompt(&full).chars().count());
    assert_eq!(full.sibling_ids(), ["S1", "S2"]);
    assert_eq!(attachment(prompt(&full), "sibling-S1.txt"), json!(first));

    let exact = ready(prepare_confirmation(&material, &options(&suffix, full_size), pass).unwrap());
    assert_eq!(exact.body(), full.body());

    let reduced =
        ready(prepare_confirmation(&material, &options(&suffix, full_size - 1), pass).unwrap());
    assert_eq!(reduced.sibling_ids(), ["S1"]);
    assert_eq!(reduced.hunk_ids(), full.hunk_ids());
    let reduced_text = prompt(&reduced);
    assert!(!reduced_text.contains("<attachment path=\"sibling-S2.txt\">"));
    assert_eq!(
        attachment(reduced_text, "repair-scope.json")["siblings"],
        json!([{"id": "S1", "path": "edge/first.txt", "attachment": "sibling-S1.txt"}])
    );
    for label in [
        "defects.json",
        "repair-summary.txt",
        "repair.diff",
        "verification.json",
    ] {
        assert_eq!(
            attachment(reduced_text, label),
            attachment(prompt(&bare), label)
        );
    }

    let hunk_ids: Vec<_> = reduced.hunk_ids().iter().map(String::as_str).collect();
    let sibling_ids: Vec<_> = reduced.sibling_ids().iter().map(String::as_str).collect();
    let scope = ConfirmationScope {
        outstanding_ids: &["F1"],
        known_finding_ids: &["F1"],
        hunk_ids: &hunk_ids,
        sibling_ids: &sibling_ids,
    };
    let mut answer = json!({
        "verdict": "confirmed", "summary": "Reviewed",
        "dispositions": [{"id": "F1", "state": "resolved", "evidence": "H1 corrects the result"}],
        "newMustFix": [], "unaccountedHunks": [],
        "siblingCases": [{"contextId": "S1", "evidence": "The sibling case still works"}]
    });
    assert!(parse_confirmation(&answer, &scope).is_ok());
    answer["siblingCases"][0]["contextId"] = json!("S2");
    assert!(parse_confirmation(&answer, &scope).is_err());

    let bare_size = prompt(&bare).len();
    let at_bare =
        ready(prepare_confirmation(&material, &options(&suffix, bare_size), pass).unwrap());
    assert_eq!(at_bare.body(), bare.body());
    assert!(at_bare.sibling_ids().is_empty());
    let too_large =
        prepare_confirmation(&material, &options(&suffix, bare_size - 1), pass).unwrap();
    assert!(matches!(
        too_large,
        Preparation::TooLarge {
            size: SizeVerdict::TooLarge,
            bytes,
        } if bytes == bare_size
    ));
}

#[test]
fn screening_sees_raw_evidence_and_even_siblings_that_would_be_dropped() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let paths = ["edge/optional.txt".into()];
    let blobs = [ConfirmBlob {
        bytes: b"optional body",
        allowed_lines: &[],
    }];
    let sources = [ConfirmSource {
        path: "code.txt",
        blob: ConfirmBlob {
            bytes: b"whole source\r\noutside the diff",
            allowed_lines: &[2],
        },
    }];
    let material = ConfirmMaterial {
        sibling_paths: &paths,
        sibling_blobs: &blobs,
        diff_sources: &sources,
        diff_allowed_lines: &[6],
        ..fixture.material()
    };
    let targets: [&[u8]; 10] = [
        b"code.txt",
        b"edge/optional.txt",
        b"whole source\r\noutside the diff",
        b"optional body",
        DIFF.as_bytes(),
        b"Incorrect result",
        SUMMARY.as_bytes(),
        b"unit",
        REMARKS[0].as_bytes(),
        OWNER.as_bytes(),
    ];

    for target in targets {
        let result = prepare_confirmation(&material, &options(&suffix, 0), |_, bytes, policy| {
            if bytes == b"whole source\r\noutside the diff" {
                assert!(matches!(policy, ScreenPolicy::Blob(lines) if lines == [2]));
            }
            if bytes == DIFF.as_bytes() {
                assert!(matches!(policy, ScreenPolicy::Diff(lines) if lines == [6]));
            }
            if bytes == target {
                vec!["fixture withheld".into()]
            } else {
                Vec::new()
            }
        })
        .unwrap();
        assert!(
            matches!(result, Preparation::Withheld(reasons) if reasons == ["fixture withheld"])
        );
    }
}

#[test]
fn invalid_exact_text_or_changed_owner_context_cannot_be_sent() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let invalid: [&[u8]; 2] = [b"\xff", b"x\0y"];

    for bytes in invalid {
        let material = ConfirmMaterial {
            diff: bytes,
            ..fixture.material()
        };
        assert!(matches!(
            prepare_confirmation(&material, &options(&suffix, 0), pass).unwrap(),
            Preparation::Withheld(_)
        ));
    }
    let altered = format!("{OWNER_PREFIX}[redacted]");
    assert!(matches!(
        prepare_confirmation(&fixture.material(), &options(&altered, 0), pass).unwrap(),
        Preparation::Withheld(_)
    ));
}

#[test]
fn confirmation_rejects_verification_for_a_different_tree() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let other = json!({"tree": "other-tree"});
    let material = ConfirmMaterial {
        checks: &other,
        ..fixture.material()
    };
    assert!(prepare_confirmation(&material, &options(&suffix, usize::MAX), pass).is_err());
}
