const OP_FOLLOWUP: &str = "6666666666666666666666666666666666666666";
const OP_DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OP_OTHER_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OP_LINUX_RUN: &str = "20260102-000000-00000000";
const OP_SEQUENCE_RUN: &str = "20260101-000000-00000000";

fn operator_run() -> Value {
    json!({
        "workflow": NAME,
        "runId": OP_SEQUENCE_RUN,
        "repository": "fixture/repo",
        "releaseVersion": "1.2.3",
        "head": HEAD,
        "base": BASE,
        "inputs": { "args": { "releasePlan": {
            "reviewer": "reviewer",
            "mainRef": "refs/heads/main",
            "finalCiWorkflow": 10,
            "platform": "linux-x64"
        } } }
    })
}

fn operator_receipt(step: &str, evidence: Value) -> Value {
    json!({ "kind": "receipt", "step": step, "attempt": 1, "evidence": evidence })
}

fn operator_rows() -> Vec<Value> {
    let squash = json!({ "number": 9, "head": HEAD, "parent": BASE, "tree": TREE });
    let ci_run = json!({
        "id": 100, "run_number": 7, "run_attempt": 2, "workflow_id": 10,
        "path": ".github/workflows/ci.yml", "event": "push", "head_branch": "main",
        "head_sha": FINAL, "status": "completed", "conclusion": "success",
        "repository": { "id": 71, "full_name": "fixture/repo" },
        "head_repository": { "id": 71, "full_name": "fixture/repo" }
    });
    let windows = json!({
        "id": 1000, "checkRunId": 2000, "name": "build-windows (push)",
        "run_id": 100, "run_attempt": 2, "head_sha": FINAL,
        "status": "completed", "conclusion": "success", "labels": ["windows-latest"],
        "steps": [
            { "name": "Rust tests", "number": 1, "status": "completed", "conclusion": "success" }
        ]
    });

    vec![
        operator_receipt(
            REVIEW,
            json!({
                "number": 9, "head": HEAD,
                "review": {
                    "id": 19, "reviewer": "reviewer", "commit": HEAD,
                    "state": "APPROVED", "submittedAt": "2026-01-01T00:00:00Z"
                },
                "ci": []
            }),
        ),
        json!({ "kind": "intent", "step": MERGE, "attempt": 1, "evidence": squash }),
        json!({ "kind": "effect", "step": MERGE, "attempt": 1, "evidence": squash }),
        json!({
            "kind": "observed", "step": MERGE, "attempt": 1, "evidence": { "commit": FINAL }
        }),
        operator_receipt(
            MERGE,
            json!({ "number": 9, "commit": FINAL, "parent": BASE, "tree": TREE }),
        ),
        operator_receipt(
            VERIFY,
            json!({
                "verification": {
                    "version": 2, "runId": "verify-child", "commit": FINAL, "tree": TREE,
                    "releasePlan": {
                        "version": 2, "run": "ci", "policyCommit": BASE, "policyBlob": TREE,
                        "github": {
                            "repository": "fixture/repo", "repositoryId": 71, "workflowId": 10,
                            "workflowPath": ".github/workflows/ci.yml", "branch": "main",
                            "checks": [
                                {
                                    "name": "build-windows (push)", "os": "windows",
                                    "runnerLabel": "windows-latest", "steps": ["Rust tests"]
                                }
                            ]
                        }
                    },
                    "outcomes": [],
                    "ciEvidence": {
                        "run": ci_run, "jobs": [windows],
                        "commit": { "sha": FINAL, "tree": { "sha": TREE } }
                    }
                },
                "remoteCi": {
                    "repository": "fixture/repo", "repositoryId": 71, "workflowId": 10,
                    "runId": 100, "runNumber": 7, "attempt": 2, "head": FINAL,
                    "event": "push", "branch": "main", "pullRequest": null, "conclusion": "success"
                }
            }),
        ),
        operator_receipt(
            TAG,
            json!({ "tag": "v1.2.3", "object": ANNOTATION, "commit": FINAL }),
        ),
        operator_receipt(
            RELEASE,
            json!({
                "id": 90, "commit": FINAL, "tag": "v1.2.3", "tagObject": ANNOTATION,
                "workflow": {
                    "repository": "fixture/repo", "workflowId": 30, "runId": 300,
                    "runNumber": 8, "attempt": 1, "head": FINAL, "event": "push",
                    "branch": "v1.2.3", "pullRequest": null, "conclusion": "success"
                },
                "assets": { (BINARY): { "id": 80, "sha256": OP_DIGEST, "size": 18 } }
            }),
        ),
        operator_receipt(
            INSTALL,
            json!({
                "version": "1.2.3", "reportedVersion": "zodchi 1.2.3", "sha256": OP_DIGEST
            }),
        ),
    ]
}

fn operator_status(run: &Value, rows: &[Value]) -> Value {
    let mut out = json!({});
    status(run, rows, &mut out);
    out
}

fn operator_evidence<'a>(rows: &'a mut [Value], step: &str) -> &'a mut Value {
    let row = rows
        .iter_mut()
        .find(|row| row["kind"] == "receipt" && row["step"] == step)
        .unwrap();
    &mut row["evidence"]
}

#[test]
fn operator_summary_reports_exact_claims_without_promoting_linux() {
    let out = operator_status(&operator_run(), &operator_rows());
    assert_eq!(
        out["releaseSummary"],
        json!({
            "review": { "state": "passed", "commit": HEAD, "reviewId": 19, "pullRequest": 9 },
            "integration": { "state": "passed", "commit": FINAL, "tree": TREE, "pullRequest": 9 },
            "windows": { "state": "passed", "commit": FINAL, "runId": 100, "attempt": 2 },
            "linux": {
                "state": "missing", "commit": null, "reason": "No Linux receipt is attached."
            },
            "installedArtifact": {
                "state": "passed", "commit": FINAL, "version": "1.2.3",
                "asset": BINARY, "sha256": OP_DIGEST
            }
        })
    );
    assert_eq!(out["receipts"][INSTALL]["sha256"], OP_DIGEST);
    assert_eq!(out["pendingEffects"], json!([]));
}

#[test]
fn operator_summary_refuses_wrong_or_missing_exact_commit_bindings() {
    let run = operator_run();

    for commit in [json!(HEAD), Value::Null] {
        let mut rows = operator_rows();
        operator_evidence(&mut rows, REVIEW)["review"]["commit"] = if commit.is_null() {
            json!(FINAL)
        } else {
            Value::Null
        };
        let out = operator_status(&run, &rows);
        assert_eq!(
            out["releaseSummary"]["review"],
            json!({
                "state": "mismatch", "commit": null,
                "reason": "Review receipt does not match the pinned head."
            })
        );
        assert_eq!(out["releaseSummary"]["integration"]["commit"], FINAL);

        let mut rows = operator_rows();
        operator_evidence(&mut rows, VERIFY)["verification"]["commit"] = commit.clone();
        let out = operator_status(&run, &rows);
        assert_eq!(
            out["releaseSummary"]["windows"],
            json!({
                "state": "mismatch", "commit": null,
                "reason": "Windows suite receipt does not match the integrated commit."
            })
        );
        assert_eq!(out["releaseSummary"]["installedArtifact"]["commit"], FINAL);

        let mut rows = operator_rows();
        operator_evidence(&mut rows, RELEASE)["commit"] = commit;
        let out = operator_status(&run, &rows);
        assert_eq!(
            out["releaseSummary"]["installedArtifact"],
            json!({
                "state": "mismatch", "commit": null,
                "reason": "Installed artifact receipt does not match the integrated release."
            })
        );
        assert_eq!(out["releaseSummary"]["windows"]["commit"], FINAL);
    }

    let mut rows = operator_rows();
    operator_evidence(&mut rows, MERGE)["commit"] = json!(OP_FOLLOWUP);
    let out = operator_status(&run, &rows);
    assert_eq!(
        out["releaseSummary"]["integration"],
        json!({
            "state": "mismatch", "commit": null,
            "reason": "Squash receipt does not match the pinned integration."
        })
    );

    rows.retain(|row| row["kind"] != "receipt" || row["step"] != MERGE);
    let out = operator_status(&run, &rows);
    assert_eq!(
        out["releaseSummary"]["integration"],
        json!({ "state": "missing", "commit": null, "reason": "No completed squash receipt." })
    );
    assert_eq!(out["releaseSummary"]["review"]["commit"], HEAD);
    for claim in ["windows", "linux", "installedArtifact"] {
        assert_eq!(
            out["releaseSummary"][claim],
            json!({
                "state": "missing", "commit": null,
                "reason": "No exact integrated commit is recorded."
            })
        );
    }
    assert_eq!(out["pendingEffects"], json!([MERGE]));
}

#[test]
fn operator_summary_requires_the_windows_job_and_the_published_binary_digest() {
    let run = operator_run();
    for (field, value) in [
        ("head_sha", json!(HEAD)),
        ("head_sha", Value::Null),
        ("run_attempt", json!(1)),
        ("conclusion", json!("skipped")),
    ] {
        let mut rows = operator_rows();
        operator_evidence(&mut rows, VERIFY)["verification"]["ciEvidence"]["jobs"][0][field] =
            value;
        let out = operator_status(&run, &rows);
        assert_eq!(
            out["releaseSummary"]["windows"]["state"], "mismatch",
            "{field}"
        );
        assert!(out["releaseSummary"]["windows"]["commit"].is_null());
    }

    let mut rows = operator_rows();
    operator_evidence(&mut rows, VERIFY)["verification"]["ciEvidence"]["jobs"][0]["steps"][0]
        ["conclusion"] = json!("skipped");
    let out = operator_status(&run, &rows);
    assert_eq!(out["releaseSummary"]["windows"]["state"], "mismatch");

    let mut rows = operator_rows();
    operator_evidence(&mut rows, VERIFY)["verification"]["releasePlan"]["github"]["checks"][0]
        ["os"] = json!("linux");
    let out = operator_status(&run, &rows);
    assert_eq!(
        out["releaseSummary"]["windows"],
        json!({ "state": "missing", "commit": null, "reason": "No Windows suite receipt." })
    );

    let mut rows = operator_rows();
    operator_evidence(&mut rows, INSTALL)["sha256"] = json!(OP_OTHER_DIGEST);
    let out = operator_status(&run, &rows);
    assert_eq!(
        out["releaseSummary"]["installedArtifact"]["state"],
        "mismatch"
    );
    assert!(out["releaseSummary"]["installedArtifact"]["commit"].is_null());
    assert_eq!(out["releaseSummary"]["integration"]["commit"], FINAL);
}

#[test]
fn operator_linux_attachment_is_exact_durable_and_does_not_change_sequence_records() {
    let mut fixture = Fixture::new();
    let run = operator_run();
    let rows = operator_rows();
    fixture.journal.write_value("run.json", &run).unwrap();
    {
        let _lock = fixture.journal.lock().unwrap();
        fixture.journal.load().unwrap();
        for row in rows {
            fixture.journal.append(row).unwrap();
        }
        fixture
            .journal
            .append(json!({ "kind": "finished", "step": INSTALL, "verdict": "passed" }))
            .unwrap();
        fixture
            .journal
            .write_value("result.json", &json!({ "verdict": "passed" }))
            .unwrap();
    }
    let original_rows = fixture.journal.snapshot().unwrap();
    let original_result = fixture.journal.read_value("result.json").unwrap();
    let receipt = json!({
        "version": 1, "runId": OP_LINUX_RUN, "commit": FINAL, "tree": TREE,
        "releasePlan": { "version": 1, "run": "local", "policyCommit": BASE, "policyBlob": TREE },
        "outcomes": [{
            "command": "node scripts/check.mjs", "source": "project.levels.release",
            "exitCode": 0, "log": fixture.home.join("release.log"), "ms": 1, "note": ""
        }]
    });

    for (field, value) in [
        ("commit", json!(HEAD)),
        ("commit", Value::Null),
        ("tree", json!(OP_FOLLOWUP)),
    ] {
        let mut wrong = receipt.clone();
        wrong[field] = value;
        assert_eq!(
            attach_linux(&fixture.journal, &run, &wrong).err().expect("attachment must be refused").0,
            "Linux receipt must be a passing local release receipt for the integrated commit and tree."
        );
        let mut out = operator_status(&run, &original_rows);
        add_linux_attachment_to_status(&fixture.journal, &mut out);
        assert_eq!(out["releaseSummary"]["linux"]["state"], "missing");
        assert!(out["releaseSummary"]["linux"]["commit"].is_null());
    }

    let mut failed = receipt.clone();
    failed["outcomes"][0]["exitCode"] = json!(1);
    assert!(attach_linux(&fixture.journal, &run, &failed).is_err());

    let mut no_merge = operator_run();
    no_merge["base"] = json!(OP_FOLLOWUP);
    assert_eq!(
        attach_linux(&fixture.journal, &no_merge, &receipt)
            .err()
            .expect("attachment must be refused")
            .0,
        "No exact integrated commit is recorded."
    );

    for _ in 0..2 {
        let exit = attach_linux(&fixture.journal, &run, &receipt).unwrap();
        assert_eq!(exit.code, 0);
        assert_eq!(
            exit.result,
            json!({ "status": "attached", "commit": FINAL, "verificationRunId": OP_LINUX_RUN })
        );
    }
    let engine_status = journal::status_at(&fixture.home, OP_SEQUENCE_RUN, crate::registry::status_hooks()).unwrap();
    assert_eq!(engine_status.result["releaseSummary"]["linux"]["state"], "passed");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStringExt;
        let native_home = fixture.home.with_file_name(std::ffi::OsString::from_vec(
            [journal::new_run_id().into_bytes(), vec![0xff]].concat(),
        ));
        fs::rename(&fixture.home, &native_home).unwrap();
        let native_status = journal::status_at(&native_home, OP_SEQUENCE_RUN, crate::registry::status_hooks());
        fs::rename(&native_home, &fixture.home).unwrap();
        assert_eq!(native_status.unwrap().result["releaseSummary"]["linux"]["state"], "passed");
    }
    let mut replacement = receipt;
    replacement["runId"] = json!("20260103-000000-00000000");
    assert_eq!(
        attach_linux(&fixture.journal, &run, &replacement)
            .err()
            .expect("attachment must be refused")
            .0,
        "A different Linux receipt is already attached."
    );

    let (reopened, _) = Journal::open(&fixture.home, OP_SEQUENCE_RUN).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), original_rows);
    assert_eq!(reopened.read_value("result.json").unwrap(), original_result);
    let mut out = operator_status(&run, &original_rows);
    add_linux_attachment_to_status(&reopened, &mut out);
    assert_eq!(
        out["releaseSummary"]["linux"],
        json!({ "state": "passed", "commit": FINAL, "runId": OP_LINUX_RUN, "source": "manual" })
    );

    let mut changed = original_rows;
    operator_evidence(&mut changed, MERGE)["commit"] = json!(OP_FOLLOWUP);
    let observed = changed
        .iter_mut()
        .find(|row| row["kind"] == "observed" && row["step"] == MERGE)
        .unwrap();
    observed["evidence"]["commit"] = json!(OP_FOLLOWUP);
    let mut out = operator_status(&run, &changed);
    add_linux_attachment_to_status(&reopened, &mut out);
    assert_eq!(out["releaseSummary"]["integration"]["commit"], OP_FOLLOWUP);
    assert_eq!(out["releaseSummary"]["linux"]["state"], "mismatch");
    assert!(out["releaseSummary"]["linux"]["commit"].is_null());
}

#[test]
fn operator_summary_reads_the_history_in_one_pass() {
    let rows: Vec<_> = (0..128)
        .map(|index| json!({ "kind": "note", "index": index }))
        .chain(operator_rows())
        .collect();
    let row_count = rows.len();
    let budget = row_count;
    let calls = Cell::new(0);
    let summary = operator_summary(
        &operator_run(),
        rows.iter().inspect(|_| {
            let actual = calls.get() + 1;
            calls.set(actual);
            assert!(
                actual <= budget,
                "scan release history: rows={row_count}, actual={actual}, budget={budget}"
            );
        }),
    );
    assert_eq!(calls.get(), row_count);
    assert_eq!(summary["integration"]["commit"], FINAL);
    assert_eq!(summary["windows"]["commit"], FINAL);
}
