//! Protected claims require their own allowance; source-run evidence grants none.

use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_engine::args;

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const GUARD: &str = "guard.txt";
const PREALLOWED: &str = "preallowed.txt";
const APPROVED: &str = "Owner-approved retained guard.\n";
const PREALLOWED_TEXT: &str = "Changed under the initial allowance.\n";
const NOTE: &str = "Retained source-run postimages are historical evidence, not write permission.";

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "--template=", "-b", "main"]);
    for (name, text) in [
        (".gitignore", ".agent-tmp/\n"),
        (".gitattributes", "* text eol=lf\n"),
        ("code.txt", "base\n"),
        (GUARD, "original guard\n"),
        (PREALLOWED, "original preallowed file\n"),
    ] {
        fs::write(repo.join(name), text).unwrap();
    }
    harness::git(repo, &["add", "--all"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("inherited-protected-context", seed),
        "Keep the inherited change and implement the named change.\n",
    )
}

fn package_args(f: &Scenario, label: &str, writer: &str) -> Value {
    let mut raw = json!({
        "label": label, "repo": f.repo(), "brief": f.brief(), "files": ["code.txt"],
        "isolated": true, "rounds": 1, "fixes": 0, "extendClaim": true,
        "protect": [GUARD, PREALLOWED], "checks": ["git --version"], "verify": []
    });
    let role = args::parse(&raw).unwrap().writer_role();
    let model = |name: &str| json!({"provider": "codex", "model": name, "effort": "medium"});
    raw["models"] = json!({
        (role): {"candidates": [model(writer)]},
        "reviewer": {"candidates": [model("fake-reviewer")]}
    });
    raw
}

#[test]
fn protected_initial_claim_is_refused_before_a_run_exists() {
    let f = scenario();
    let head = f.git(&["rev-parse", "HEAD"]);
    let index = f.repo().join(".git").join("index");
    let before = fs::read(&index).unwrap();
    let mut raw = package_args(&f, "unallowed-claim", "fake-writer");
    raw["files"] = json!([GUARD]);

    let out = f.start("code-package", raw);
    assert_ne!(out.code, 0);
    let result = out.json();
    assert_eq!(
        result["refused"],
        "Protected write claim requires args.allowCheckChanges: guard.txt."
    );
    assert!(result.get("runId").is_none());
    let flows = f.root().join("zodchi").join("flows");
    assert!(!flows.exists() || fs::read_dir(flows).unwrap().next().is_none());
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());
    assert_eq!(f.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(index).unwrap(), before);
}

#[test]
fn the_source_owner_decision_reaches_both_roles_as_context() {
    let f = scenario();
    let head = f.git(&["rev-parse", "HEAD"]);
    let mut source = package_args(&f, "source-protected", "fake-writer");
    source["allowCheckChanges"] = json!([PREALLOWED]);
    let changes: Vec<_> = [(GUARD, APPROVED), (PREALLOWED, PREALLOWED_TEXT)]
        .into_iter()
        .map(|(path, text)| {
            let blob = f.git(&["rev-parse", &format!("{head}:{path}")]);
            json!({
                "op": "modify", "path": path, "from": null, "baseBlob": blob,
                "content": text, "edits": null
            })
        })
        .collect();
    f.answer(
        "write",
        json!({
            "status": "done", "summary": "Edited both files", "unverified": [],
            "questions": [], "changes": changes
        }),
    );
    f.review(1, true);
    let waiting = f.start("code-package", source).expect_code(2).json();
    let source_id = waiting["runId"].as_str().unwrap();
    assert!(f.events(source_id).iter().any(|event| {
        event["kind"] == "waiting"
            && event["reason"] == "protected change"
            && event["scope"] == json!([GUARD])
    }));

    let scope = f.root().join("scope.json");
    fs::write(&scope, json!([GUARD]).to_string()).unwrap();
    f.invoke(&[
        "flow",
        "reply",
        source_id,
        "--allow-files",
        scope.to_str().unwrap(),
    ])
    .expect_code(0);
    let source = f.resume(source_id).expect_code(0).json();
    assert_eq!(source["approved"], true);
    let seed = source["candidate"]["commit"].as_str().unwrap();
    assert_eq!(f.git(&["rev-parse", "HEAD"]), head);

    let mut successor = package_args(&f, "successor-protected", "second-writer");
    successor["sourceRun"] = json!(source_id);
    successor["files"] = json!(["code.txt", GUARD, PREALLOWED]);
    successor["allowCheckChanges"] = json!([PREALLOWED]);
    let turns_before = f.turns();
    let refused = f.start("code-package", successor.clone()).json();
    assert_eq!(
        refused["refused"],
        "Protected write claim requires args.allowCheckChanges: guard.txt."
    );
    assert!(refused.get("runId").is_none());
    assert_eq!(f.turns(), turns_before);

    successor["allowCheckChanges"] = json!([GUARD, PREALLOWED]);
    f.patch("write", "base\n", "successor implementation\n");
    let result = f.start("code-package", successor).expect_code(0).json();
    assert_eq!(result["approved"], true);
    assert_eq!(result["seed"], seed);
    let id = result["runId"].as_str().unwrap();
    let record = f
        .root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("run.json");
    let run: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    assert_eq!(
        run["history"]["ownerApprovedProtectedEdits"],
        json!({
            "note": NOTE,
            "edits": [{"path": GUARD, "mode": "100644", "after": APPROVED}],
            "omitted": 0
        })
    );

    let turns = f.turns();
    let new_turns = &turns[turns_before.len()..];
    for step in ["write", "review 1"] {
        let turn = new_turns.iter().find(|turn| turn["step"] == step).unwrap();
        let prompt = turn["prompt"].as_str().unwrap();
        for marker in [
            "previous-package.json",
            "ownerApprovedProtectedEdits",
            NOTE,
            APPROVED.trim_end(),
        ] {
            assert!(prompt.contains(marker), "{step} missing {marker:?}");
        }
    }
}
