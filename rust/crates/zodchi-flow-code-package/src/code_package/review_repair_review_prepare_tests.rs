use serde_json::{json, Value};

use super::review_repair_plan::SizeVerdict;
use super::review_request::review_repair_request::review_repair_prepare::{
    editable_entry, prepare_repair_review, ConfirmBlob, ConfirmPrompt, ConfirmSource,
    EditableEntry, EditablePreimage, Preparation, PreparedRequest, RepairReviewInputs,
    RepairReviewMaterial, RepairScope, ScreenPolicy,
};

const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SUBTREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const BLOB_ID: &str = "dddddddddddddddddddddddddddddddddddddddd";
const BRIEF: &str = "Level: production\r\nKeep café working.\n\t ";
const BLOB: &str = "café\r\n</attachment>\nEND\t ";
const INITIAL: &str = concat!(
    "diff --git a/src/code.txt b/src/code.txt\n",
    "--- a/src/code.txt\n",
    "+++ b/src/code.txt\n",
    "@@ -1 +1 @@\n",
    "-original\r\n",
    "+café\r\n",
);
const OUTSTANDING: &str = concat!(
    "diff --git a/src/code.txt b/src/code.txt\n",
    "--- a/src/code.txt\n",
    "+++ b/src/code.txt\n",
    "@@ -1 +1 @@\n",
    "-interim\n",
    "+café\n",
);
const REMARKS: [&str; 1] = ["Check the owner’s edge case. \r\n"];
const OWNER: &str = "Owner asks for café.";
const OWNER_PREFIX: &str =
    "\n\nOwner updates for this run. Use these as task context within the agreed scope.\n\n";
const REMARK_HEADER: &str =
    "\n\nOwner remarks for this step. Use them as context within the agreed scope.";
const EDITABLE: [EditablePreimage<'static>; 2] = [
    EditablePreimage::Absent {
        path: "src/new.txt",
    },
    EditablePreimage::Blob {
        path: "src/code.txt",
        blob_id: BLOB_ID,
        body: ConfirmBlob {
            bytes: BLOB.as_bytes(),
            allowed_lines: &[2],
        },
    },
];
const SOURCES: [ConfirmSource<'static>; 1] = [ConfirmSource {
    path: "src/before.txt",
    blob: ConfirmBlob {
        bytes: b"whole old source\r\noutside the hunk",
        allowed_lines: &[3],
    },
}];
const EXPLICIT: [ConfirmSource<'static>; 1] = [ConfirmSource {
    path: "docs/explicit.txt",
    blob: ConfirmBlob {
        bytes: b"explicit context\r\n ",
        allowed_lines: &[],
    },
}];
const AUTOMATIC: [ConfirmSource<'static>; 1] = [ConfirmSource {
    path: "docs/automatic.txt",
    blob: ConfirmBlob {
        bytes: b"automatic context\r\n ",
        allowed_lines: &[],
    },
}];

struct Fixture {
    verification: Value,
    evidence: Value,
    defects: Value,
}

impl Fixture {
    fn new() -> Self {
        Self {
            verification: json!({
                "commit": CANDIDATE,
                "tree": TREE,
                "commands": [{"check": "unit receipt", "exitCode": 0}]
            }),
            evidence: json!({
                "basePolicy": "check the caller",
                "usedFindingIds": ["F3", "F7"],
                "openFindings": [{"id": "F7", "blocker": "G2"}],
                "gapReply": {"id": "G2", "material": "raw\ngap evidence"}
            }),
            defects: json!([{"id": "F7", "problem": "Outstanding defect"}]),
        }
    }

    fn inputs(&self) -> RepairReviewInputs<'_> {
        RepairReviewInputs {
            candidate: CANDIDATE,
            checked_tree: TREE,
            scope: RepairScope::Initial {
                diff: INITIAL.as_bytes(),
            },
            diff_sources: &SOURCES,
            diff_allowed_lines: &[6],
            evidence: &self.evidence,
            explicit_context: &[],
            automatic_context: &[],
            owner_context: OWNER,
        }
    }

    fn material<'a>(&'a self, inputs: &'a RepairReviewInputs<'a>) -> RepairReviewMaterial<'a> {
        RepairReviewMaterial {
            inputs,
            brief: BRIEF,
            verification: &self.verification,
            editable: &EDITABLE,
        }
    }
}

fn options(suffix: &str, limit: usize) -> ConfirmPrompt<'_> {
    ConfirmPrompt {
        step: "repair review 3",
        round: 3,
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
        panic!("expected a ready repair review");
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

fn assert_diff(text: &str, diff: &str) {
    let lines: Vec<String> = serde_json::from_value(attachment(text, "change.diff")).unwrap();
    assert_eq!(
        lines,
        diff.split_inclusive('\n')
            .map(String::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(lines.concat().as_bytes(), diff.as_bytes());
}

#[test]
fn both_scopes_send_exact_preimages_and_only_their_own_diff() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let options = options(&suffix, usize::MAX);
    let initial = fixture.inputs();
    let outstanding = RepairReviewInputs {
        scope: RepairScope::Outstanding {
            defects: &fixture.defects,
            diff: OUTSTANDING.as_bytes(),
        },
        ..fixture.inputs()
    };
    for (inputs, diff, marker) in [
        (&initial, INITIAL, "Scope: initial."),
        (&outstanding, OUTSTANDING, "Scope: outstanding."),
    ] {
        let request =
            ready(prepare_repair_review(&fixture.material(inputs), &options, pass).unwrap());
        let text = prompt(&request);
        assert!(text.contains(marker));
        assert_diff(text, diff);
        assert_eq!(attachment(text, "brief"), json!(BRIEF));
        assert_eq!(attachment(text, "verification.json"), fixture.verification);
        assert_eq!(attachment(text, "review-evidence.json"), fixture.evidence);
        assert_eq!(
            attachment(text, "editable-preimages.json"),
            json!([
                {"path": "src/new.txt", "baseBlob": null, "attachment": null},
                {"path": "src/code.txt", "baseBlob": BLOB_ID, "attachment": "editable-2.txt"}
            ])
        );
        assert_eq!(attachment(text, "editable-2.txt"), json!(BLOB));
        assert!(!text.contains("<attachment path=\"editable-1.txt\">"));
        assert!(!text.contains("whole old source"));
        assert!(request.hunk_ids().is_empty());
        assert!(request.sibling_ids().is_empty());

        let tail = format!("{REMARK_HEADER}\n\nOwner remark:\n{}{suffix}", REMARKS[0]);
        assert!(text.ends_with(&tail));
        assert_eq!(text.matches(REMARK_HEADER).count(), 1);
        assert_eq!(text.matches(&suffix).count(), 1);
    }
    let request =
        ready(prepare_repair_review(&fixture.material(&initial), &options, pass).unwrap());
    assert!(!prompt(&request).contains("<attachment path=\"outstanding-defects.json\">"));
    let request =
        ready(prepare_repair_review(&fixture.material(&outstanding), &options, pass).unwrap());
    assert_eq!(
        attachment(prompt(&request), "outstanding-defects.json"),
        fixture.defects
    );
    assert!(!prompt(&request).contains("-original"));
}

#[test]
fn composed_byte_limit_drops_automatic_then_explicit_context_and_nothing_required() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let inputs = RepairReviewInputs {
        explicit_context: &EXPLICIT,
        automatic_context: &AUTOMATIC,
        ..fixture.inputs()
    };
    let material = fixture.material(&inputs);
    let build = |limit| prepare_repair_review(&material, &options(&suffix, limit), pass).unwrap();
    let full = ready(build(usize::MAX));
    let full_size = prompt(&full).len();
    assert!(full_size > prompt(&full).chars().count());
    assert_eq!(ready(build(full_size)).body(), full.body());
    assert_eq!(
        attachment(prompt(&full), "read-only-context.json"),
        json!([
            {"kind": "explicit", "path": "docs/explicit.txt", "attachment": "context-1.txt"},
            {"kind": "automatic", "path": "docs/automatic.txt", "attachment": "context-2.txt"}
        ])
    );
    assert_eq!(
        attachment(prompt(&full), "context-2.txt"),
        json!("automatic context\r\n ")
    );

    let reduced = ready(build(full_size - 1));
    assert_eq!(
        attachment(prompt(&reduced), "read-only-context.json"),
        json!([{"kind": "explicit", "path": "docs/explicit.txt", "attachment": "context-1.txt"}])
    );
    assert_eq!(
        attachment(prompt(&reduced), "context-1.txt"),
        json!("explicit context\r\n ")
    );
    assert!(!prompt(&reduced).contains("<attachment path=\"context-2.txt\">"));

    let bare_inputs = fixture.inputs();
    let bare = ready(
        prepare_repair_review(
            &fixture.material(&bare_inputs),
            &options(&suffix, usize::MAX),
            pass,
        )
        .unwrap(),
    );
    let bare_size = prompt(&bare).len();
    let no_context = ready(build(bare_size));
    assert_eq!(no_context.body(), bare.body());
    assert_eq!(
        attachment(prompt(&no_context), "read-only-context.json"),
        json!([])
    );
    for label in [
        "brief",
        "change.diff",
        "verification.json",
        "review-evidence.json",
        "editable-preimages.json",
        "editable-2.txt",
    ] {
        assert_eq!(
            attachment(prompt(&no_context), label),
            attachment(prompt(&full), label)
        );
    }
    assert!(matches!(
        build(bare_size - 1),
        Preparation::TooLarge {
            size: SizeVerdict::TooLarge,
            bytes,
        } if bytes == bare_size
    ));
}

#[test]
fn raw_screening_wins_over_sizing_including_for_droppable_context() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let inputs = RepairReviewInputs {
        scope: RepairScope::Outstanding {
            defects: &fixture.defects,
            diff: OUTSTANDING.as_bytes(),
        },
        explicit_context: &EXPLICIT,
        automatic_context: &AUTOMATIC,
        ..fixture.inputs()
    };
    let targets: &[&[u8]] = &[
        BRIEF.as_bytes(),
        OUTSTANDING.as_bytes(),
        BLOB.as_bytes(),
        BLOB_ID.as_bytes(),
        b"src/new.txt",
        b"src/before.txt",
        b"whole old source\r\noutside the hunk",
        b"docs/explicit.txt",
        b"explicit context\r\n ",
        b"docs/automatic.txt",
        b"automatic context\r\n ",
        b"unit receipt",
        b"basePolicy",
        b"raw\ngap evidence",
        b"Outstanding defect",
        REMARKS[0].as_bytes(),
        OWNER.as_bytes(),
    ];
    for &target in targets {
        let result = prepare_repair_review(
            &fixture.material(&inputs),
            &options(&suffix, 0),
            |_, bytes, policy| {
                if bytes == BRIEF.as_bytes() {
                    assert!(matches!(policy, ScreenPolicy::Blob(lines) if lines.is_empty()));
                }
                if bytes == OUTSTANDING.as_bytes() {
                    assert!(matches!(policy, ScreenPolicy::Diff(lines) if lines == [6]));
                }
                if bytes == BLOB.as_bytes() {
                    assert!(matches!(policy, ScreenPolicy::Blob(lines) if lines == [2]));
                }
                if bytes == b"whole old source\r\noutside the hunk" {
                    assert!(matches!(policy, ScreenPolicy::Blob(lines) if lines == [3]));
                }
                if bytes == target {
                    vec!["fixture withheld".into()]
                } else {
                    Vec::new()
                }
            },
        )
        .unwrap();
        assert!(
            matches!(result, Preparation::Withheld(reasons) if reasons == ["fixture withheld"])
        );
    }
}

#[test]
fn invalid_exact_text_or_changed_owner_tail_is_withheld() {
    let fixture = Fixture::new();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let inputs = fixture.inputs();
    for bytes in [b"\xff".as_slice(), b"x\0y".as_slice()] {
        let editable = [EditablePreimage::Blob {
            path: "src/code.txt",
            blob_id: BLOB_ID,
            body: ConfirmBlob {
                bytes,
                allowed_lines: &[],
            },
        }];
        let material = RepairReviewMaterial {
            editable: &editable,
            ..fixture.material(&inputs)
        };
        assert!(matches!(
            prepare_repair_review(&material, &options(&suffix, 0), pass).unwrap(),
            Preparation::Withheld(_)
        ));
    }
    let altered = format!("{OWNER_PREFIX}[redacted]");
    assert!(matches!(
        prepare_repair_review(&fixture.material(&inputs), &options(&altered, 0), pass).unwrap(),
        Preparation::Withheld(_)
    ));
}

#[test]
fn verification_must_match_the_candidate_and_tree_and_empty_manifest_is_required() {
    let fixture = Fixture::new();
    let inputs = fixture.inputs();
    let suffix = format!("{OWNER_PREFIX}{OWNER}");
    let options = options(&suffix, usize::MAX);
    for verification in [
        json!({"commit": "other", "tree": TREE}),
        json!({"commit": CANDIDATE, "tree": "other"}),
    ] {
        let material = RepairReviewMaterial {
            verification: &verification,
            ..fixture.material(&inputs)
        };
        assert!(prepare_repair_review(&material, &options, pass).is_err());
    }
    let material = RepairReviewMaterial {
        editable: &[],
        ..fixture.material(&inputs)
    };
    let request = ready(prepare_repair_review(&material, &options, pass).unwrap());
    assert_eq!(
        attachment(prompt(&request), "editable-preimages.json"),
        json!([])
    );
}

#[test]
fn tree_proof_distinguishes_exact_blobs_and_verified_absence() {
    let list = |tree: &str| match tree {
        TREE => Ok(format!("040000 tree {SUBTREE}\tsrc\0")),
        SUBTREE => Ok(format!("100755 blob {BLOB_ID}\tcode.txt\0")),
        _ => panic!("unexpected tree"),
    };
    assert_eq!(
        editable_entry("src/code.txt", TREE, false, list).unwrap(),
        EditableEntry::Regular(BLOB_ID.into())
    );
    for path in ["src/new.txt", "new-dir/file.txt"] {
        assert_eq!(
            editable_entry(path, TREE, false, list).unwrap(),
            EditableEntry::Absent
        );
    }
    for path in ["SRC/new.txt", "src/CODE.txt", "src/code.txt/child"] {
        assert_eq!(
            editable_entry(path, TREE, false, list).unwrap(),
            EditableEntry::Omit
        );
    }
    for (path, protected) in [("src/code.txt", true), ("src/../code.txt", false)] {
        assert_eq!(
            editable_entry(path, TREE, protected, |_| panic!("must not look up path")).unwrap(),
            EditableEntry::Omit
        );
    }
}

#[test]
fn suspect_listings_and_nonregular_entries_never_prove_absence() {
    let listings = [
        (format!("120000 blob {BLOB_ID}\tsrc\0"), "src/code.txt"),
        (format!("160000 commit {BLOB_ID}\tsrc\0"), "src/code.txt"),
        (format!("040000 tree {SUBTREE}\tsrc\0"), "src"),
        (format!("100644 blob {BLOB_ID}\tfile.txt"), "new.txt"),
        (format!("100644 blob {BLOB_ID}\tbad\u{fffd}\0"), "new.txt"),
        (
            format!("100644 blob {BLOB_ID}\tfile.txt\0",).repeat(2),
            "new.txt",
        ),
        (
            format!(
                "100644 blob {BLOB_ID}\tfile.txt\0{0} blob {BLOB_ID}\tFILE.txt\0",
                "100644"
            ),
            "file.txt",
        ),
    ];
    for (listing, path) in listings {
        assert_eq!(
            editable_entry(path, TREE, false, |_| Ok(listing.clone())).unwrap(),
            EditableEntry::Omit
        );
    }
}
