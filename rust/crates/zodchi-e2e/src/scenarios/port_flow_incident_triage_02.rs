use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{copy_flow_files, FlowWorld},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const FIXTURES: &str = "scripts/e2e/fixtures/incident-triage";
const FOREIGN_OWNER: &str = r#"{"token":"0123456789abcdef0123456789abcdef"}"#;
const PARTIAL_RECEIPT: &str = r#"{"id":"#;

pub fn flow_incident_triage_fixture_stale_no_deploy(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-incident-triage-fixture-stale-no-deploy",
        "incident-fixture-stale-no-deploy",
        |w, exe, obs| {
            let f = FlowWorld::create(w)?;
            let fixture = w.checkout()?.join(FIXTURES);
            let name = "stale-no-deploy";
            let cases = fixture.join("cases");
            let case = cases.join(name);
            let spec = read_json(&case.join("case.json"))?;
            let local = w.dir.join("fixture");
            copy_flow_files(
                &cases.join(spec["adapterFrom"].as_str().unwrap_or(name)),
                &local,
            )?;
            let adapter_path = local.join("adapter.json");
            let mut adapter = read_json(&adapter_path)?;
            let node = node_executable()?;
            let operations = adapter["operations"]
                .as_object_mut()
                .ok_or_else(|| io::Error::other("fixture adapter is missing its operations"))?;
            for operation in operations.values_mut() {
                let argv = &mut operation["argv"];
                if argv[0] == "node" && argv[1] == "../../product.mjs" {
                    argv[0] = json!(node);
                    argv[1] = json!(fixture.join("product.mjs"));
                }
            }
            write_json(&adapter_path, &adapter)?;
            let fake = copy_flow_fake(w)?;
            let expected = &spec["expect"];
            let no_revision = expected["noRevision"] == true;
            if !no_revision {
                f.answer("classify", &read_json(&case.join("classification.json"))?)?;
            }
            let input = write_args(
                w,
                &adapter_path,
                "case-stale-no-deploy",
                field(&spec, "report")?,
                spec.get("params"),
            )?;
            observe(w, obs, "adapter", adapter);
            observe(w, obs, "args", read_json(&input)?);

            let run = cli(w, exe, &["--args", path_text(&input)?], Some(&fake), None)?;
            let tmp = w.dir.join("incident");
            if no_revision {
                equal(w, "invalid fixture adapter is refused", run.code, 2)?;
                let exists = tmp.try_exists()?;
                observe(w, obs, "incidentPresent", json!(exists));
                let untouched =
                    !exists && observe_steps(w, obs, &f, "classifierSteps")? == json!([]);
                return check(w, "refusal precedes reads and model calls", untouched);
            }
            equal(
                w,
                "fixture reaches its expected state",
                &run.json["state"],
                &expected["state"],
            )?;
            if expected["route"]
                .as_str()
                .is_some_and(|route| !route.is_empty())
            {
                equal(
                    w,
                    "fixture reaches its expected route",
                    &run.json["route"],
                    &expected["route"],
                )?;
            }
            let revision = tmp.join("rev-1");
            let evidence = read_json(&revision.join("evidence.json"))?;
            let classification = read_json(&revision.join("classification.json"))?;
            let draft = fs::read_to_string(revision.join("draft.md"))?;
            observe(w, obs, "evidence", evidence.clone());
            observe(w, obs, "classification", classification.clone());
            observe(w, obs, "draft", json!(draft));

            let items = array(&evidence["items"], "evidence items")?;
            let outcomes = expected["outcomes"]
                .as_object()
                .ok_or_else(|| io::Error::other("fixture has no expected outcomes"))?;
            for (id, outcome) in outcomes {
                let actual = items.iter().find(|item| item["id"] == id.as_str());
                equal(
                    w,
                    &format!("{id} outcome"),
                    actual.map_or(&Value::Null, |item| &item["outcome"]),
                    outcome,
                )?;
            }
            if let Some(refusals) = expected["refusedIncludes"].as_array() {
                for text in refusals {
                    let text = text
                        .as_str()
                        .ok_or_else(|| io::Error::other("invalid refusal excerpt"))?;
                    let refused = array(&classification["refused"], "classification refusals")?;
                    check(
                        w,
                        &format!("refusal includes {text}"),
                        refused.iter().any(|r| contains(r, text)),
                    )?;
                }
            }
            for text in array(&expected["draftIncludes"], "expected draft excerpts")? {
                let text = text
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid draft excerpt"))?;
                check(w, &format!("draft includes {text}"), draft.contains(text))?;
            }
            for id in array(&expected["gapFor"], "expected evidence gaps")? {
                let id_text = id
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid evidence ID"))?;
                let gaps = array(&classification["gaps"], "classification gaps")?;
                check(
                    w,
                    &format!("gap covers {id_text}"),
                    gaps.iter().any(|gap| {
                        gap["evidence"]
                            .as_array()
                            .is_some_and(|ids| ids.contains(id))
                    }),
                )?;
            }
            let steps = observe_steps(w, obs, &f, "classifierSteps")?;
            equal(
                w,
                "one classifier call and no follow-on dispatch",
                steps,
                json!(["classify"]),
            )?;
            let locked = tmp.join(".lock").try_exists()?;
            observe(w, obs, "lockPresent", json!(locked));
            check(w, "final revision releases its lock", !locked)
        },
    )
}

pub fn flow_incident_triage_oversized_failure(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-oversized-failure";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        FlowWorld::create(w)?;
        let program = w.dir.join("oversized.mjs");
        let secret = "opaqueSyntheticCredential123";
        fs::write(
            &program,
            r#"
const mode = process.argv[2];
const noisy = "x".repeat(32768);
if (mode === "fail") {
  process.stdout.write("permission denied\nAuthorization: Bearer __FIXTURE_SECRET__\n" + noisy);
  process.exitCode = 1;
} else if (mode === "stdout") {
  process.stdout.write("status\n" + noisy);
} else if (mode === "stderr") {
  process.stdout.write("status\n");
  process.stderr.write("permission denied\n" + noisy);
} else {
  process.stdout.write("dependent status\n");
}
"#
            .replace("__FIXTURE_SECRET__", secret),
        )?;
        let node = node_executable()?;
        let adapter_path = w.dir.join("adapter.json");
        let adapter = json!({"adapterVersion": 1, "product": "Catalog", "owner": "owner", "operations": {
            "first": {"description": "read status", "argv": [node, program, "fail"], "maxBytes": 256},
            "second": {"description": "dependent read", "argv": [node, program], "after": ["first"]},
            "stdout": {"description": "read noisy stdout", "argv": [node, program, "stdout"], "maxBytes": 256},
            "stderr": {"description": "read noisy stderr", "argv": [node, program, "stderr"], "maxBytes": 1024, "after": ["stdout"]},
            "dependent": {"description": "read after both successes", "argv": [node, program], "after": ["stdout", "stderr"]}
        }});
        write_json(&adapter_path, &adapter)?;
        let fake = copy_flow_fake(w)?;
        let input = write_args(
            w,
            &adapter_path,
            "case",
            &format!("Authorization: Bearer {secret}"),
            None,
        )?;
        observe(w, obs, "adapter", adapter);
        observe(w, obs, "args", read_json(&input)?);
        cli(w, exe, &["--args", path_text(&input)?], Some(&fake), None)?;

        let (_, run_dir) = recorded_run(w, obs)?;
        let reads = run_dir.join("reads");
        let first = observe_receipt(w, obs, &reads, "E2")?;
        let second = observe_receipt(w, obs, &reads, "E3")?;
        check(
            w,
            "oversized failing output is not successful",
            first["outcome"] == "refused" || first["outcome"] == "failed",
        )?;
        equal(
            w,
            "oversized output preserves the real nonzero exit code",
            &first["exitCode"],
            &json!(1),
        )?;
        equal(
            w,
            "the permission denial is still recognized",
            &first["outcome"],
            &json!("refused"),
        )?;
        equal(
            w,
            "capture limit is reported",
            &first["truncated"],
            &json!(true),
        )?;
        equal(
            w,
            "dependent read is not executed",
            &second["outcome"],
            &json!("skipped"),
        )?;
        let stdout = observe_receipt(w, obs, &reads, "E4")?;
        let stderr = observe_receipt(w, obs, &reads, "E5")?;
        equal(
            w,
            "large stdout is truncated and stays successful",
            json!([stdout["outcome"], stdout["exitCode"], stdout["truncated"]]),
            json!(["ok", 0, true]),
        )?;
        equal(
            w,
            "large stderr is truncated and stays successful",
            json!([stderr["outcome"], stderr["exitCode"], stderr["truncated"]]),
            json!(["ok", 0, true]),
        )?;
        equal(
            w,
            "both excerpts are clipped to their byte limits",
            [
                field(&stdout, "excerpt")?.len(),
                field(&stderr, "stderrExcerpt")?.len(),
            ],
            [256_usize, 2000],
        )?;
        let dependent = observe_receipt(w, obs, &reads, "E6")?;
        equal(
            w,
            "the read depending on both successes runs",
            &dependent["outcome"],
            &json!("ok"),
        )?;
        let material = run_dir.join("material.json");
        let clean = !fs::read_to_string(&material)?.contains(secret);
        observe(w, obs, "materialCredentialAbsent", json!(clean));
        check(w, "saved collection plan excludes the credential", clean)?;
        let requests = directory_names(&run_dir.join("requests"))?;
        observe(w, obs, "requestFiles", json!(requests));
        check(w, "classifier request was recorded", !requests.is_empty())?;
        for file in requests {
            let clean = !fs::read_to_string(run_dir.join("requests").join(&file))?.contains(secret);
            observe(
                w,
                obs,
                "requestCredentialAbsent",
                json!({"file": file, "absent": clean}),
            );
            check(w, "classifier request excludes the credential", clean)?;
        }
        for file in directory_names(&reads)? {
            let clean = !fs::read_to_string(reads.join(&file))?.contains(secret);
            observe(
                w,
                obs,
                "receiptCredentialAbsent",
                json!({"file": file, "absent": clean}),
            );
            check(w, "saved evidence excludes the credential", clean)?;
        }
        Ok(())
    })
}

pub fn flow_incident_triage_recovery(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-recovery";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        let fake = copy_flow_fake(w)?;
        let input = waiting_fixture(w, obs, &f, false)?;
        let tmp = w.dir.join("incident");
        let stage = cli(
            w,
            exe,
            &["--args", path_text(&input)?],
            Some(&fake),
            Some("incident lock stage"),
        )?;
        equal(
            w,
            "the run stops after creating its private staging directory",
            stage.code,
            75,
        )?;
        let (run_id, run_dir) = recorded_run(w, obs)?;
        for (cut, assertion) in [
            (
                "incident lock owner",
                "the run stops after syncing its staged owner",
            ),
            (
                "incident lock published",
                "the run stops after publishing the complete lock",
            ),
            (
                "incident receipt published E1",
                "the run stops between receipt publication and its completion event",
            ),
            (
                "incident receipt synced E2",
                "the run stops after syncing the external read before publication",
            ),
        ] {
            let result = cli(w, exe, &["--resume", &run_id], Some(&fake), Some(cut))?;
            equal(w, assertion, result.code, 75)?;
        }
        let reads = run_dir.join("reads");
        let pending = reads.join("E2.pending");
        let mut saved = read_json(&pending)?;
        observe(w, obs, "syncedExternalRead", saved.clone());
        // A first-attempt receipt from an older run has no attempt field.
        saved
            .as_object_mut()
            .ok_or_else(|| io::Error::other("the pending receipt must be an object"))?
            .remove("attempt");
        write_json(&pending, &saved)?;
        fs::write(w.dir.join("adapter/data/status.txt"), "changed status\n")?;

        let collected = cli(
            w,
            exe,
            &["--resume", &run_id],
            Some(&fake),
            Some("collect incident evidence"),
        )?;
        equal(
            w,
            "the run stops after saving the evidence and before submitting the classifier",
            collected.code,
            75,
        )?;
        let evidence_at_cut = tmp.join("rev-1/evidence.json");
        let frozen = fs::read_to_string(&evidence_at_cut)?;
        let stamp = zodchi_flow_engine::video_media::stamp(&evidence_at_cut)
            .map_err(|error| io::Error::other(error.to_string()))?;
        observe(w, obs, "evidenceAtCollectionCut", json!(frozen));
        observe(w, obs, "evidenceStampAtCollectionCut", stamp.clone());
        check(
            w,
            "the evidence cut saved the recovered read",
            frozen.contains("original status"),
        )?;
        let journal = run_dir.join("events.jsonl");
        let entries = read_journal(&journal)?;
        observe(w, obs, "journalAtCollectionCut", json!(entries));
        check(
            w,
            "evidence was saved before the classifier intent",
            !entries
                .iter()
                .any(|e| e["kind"] == "intent" && e["step"] == "classify"),
        )?;
        let steps = observe_steps(w, obs, &f, "classifierStepsAtCollectionCut")?;
        equal(
            w,
            "no classifier turn before the evidence cut",
            steps,
            json!([]),
        )?;

        let submit = cli(
            w,
            exe,
            &["--resume", &run_id],
            Some(&fake),
            Some("submit classify"),
        )?;
        equal(
            w,
            "the run stops after submitting the classifier",
            submit.code,
            75,
        )?;
        let pending_present = pending.try_exists()?;
        let receipt_present = reads.join("E2.json").try_exists()?;
        observe(
            w,
            obs,
            "legacyReceiptPublication",
            json!({
                "pendingPresent": pending_present,
                "receiptPresent": receipt_present
            }),
        );
        check(
            w,
            "resume publishes the legacy pending receipt",
            !pending_present && receipt_present,
        )?;
        for (cut, assertion) in [
            (
                "publish incident",
                "the run stops after publishing the incident pointer",
            ),
            (
                "incident lock released",
                "the run stops after moving its lock to the tombstone",
            ),
        ] {
            let result = cli(w, exe, &["--resume", &run_id], Some(&fake), Some(cut))?;
            equal(w, assertion, result.code, 75)?;
        }

        let foreign_dir = tmp.join(".lock");
        fs::create_dir(&foreign_dir)?;
        let foreign_owner = foreign_dir.join("owner");
        fs::write(&foreign_owner, FOREIGN_OWNER)?;
        let synced = cli(
            w,
            exe,
            &["--resume", &run_id],
            Some(&fake),
            Some("incident lock release synced"),
        )?;
        equal(
            w,
            "resume syncs the incident directory before finishing",
            synced.code,
            75,
        )?;
        let entries = read_journal(&journal)?;
        observe(w, obs, "journalAtReleaseSync", json!(entries));
        check(
            w,
            "the journal is unfinished at the sync boundary",
            !entries.iter().any(|e| e["kind"] == "finished"),
        )?;
        let owner = fs::read_to_string(&foreign_owner)?;
        observe(w, obs, "foreignOwnerAtReleaseSync", json!(owner));
        equal(
            w,
            "sync preserves a later run's lock",
            owner.as_str(),
            FOREIGN_OWNER,
        )?;
        let cleanup = cli(
            w,
            exe,
            &["--resume", &run_id],
            Some(&fake),
            Some("incident lock cleanup"),
        )?;
        equal(
            w,
            "the run stops while cleaning its released lock",
            cleanup.code,
            75,
        )?;
        let result = cli(w, exe, &["--resume", &run_id], Some(&fake), None)?;
        equal(w, "the same run completes", result.code, 0)?;
        let owner = fs::read_to_string(&foreign_owner)?;
        observe(w, obs, "foreignOwnerAtCompletion", json!(owner));
        equal(
            w,
            "resume preserves a later run's lock",
            owner.as_str(),
            FOREIGN_OWNER,
        )?;
        let evidence = fs::read_to_string(result_file(&result.json, "evidence")?)?;
        observe(w, obs, "publishedEvidence", json!(evidence));
        equal(
            w,
            "the published evidence is the saved evidence from the cut",
            &evidence,
            &frozen,
        )?;
        equal(
            w,
            "the result identifies the evidence saved at the cut",
            &result.json["evidenceSha256"],
            &stamp["sha256"],
        )?;
        check(
            w,
            "the saved read is reused",
            evidence.contains("original status") && !evidence.contains("changed status"),
        )?;
        let classification = read_json(result_file(&result.json, "classification")?)?;
        observe(w, obs, "publishedClassification", classification.clone());
        equal(
            w,
            "the classification retains the submitted key",
            field(&classification["classifier"], "key")?,
            field(&result.json, "jobKey")?,
        )?;
        let steps = observe_steps(w, obs, &f, "classifierStepsAtCompletion")?;
        equal(
            w,
            "the classifier is not called again",
            steps,
            json!(["classify"]),
        )
    })
}

pub fn flow_incident_triage_unresolved_read(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-unresolved-read";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        let input = waiting_fixture(w, obs, &f, true)?;
        let saved = cli(
            w,
            exe,
            &["--args", path_text(&input)?],
            None,
            Some("incident receipt E2"),
        )?;
        equal(w, "the first external read has a receipt", saved.code, 75)?;
        let (run_id, run_dir) = recorded_run(w, obs)?;
        let lock = w.dir.join("incident/.lock");
        let owner = lock.join("owner");
        let original_owner = fs::read(&owner)?;
        observe(w, obs, "originalOwner", json!(original_owner));
        fs::write(&owner, FOREIGN_OWNER)?;
        let blocked = cli(w, exe, &["--resume", &run_id], None, None)?;
        check(w, "resume refuses the foreign lock", blocked.code != 0)?;
        let blocked_owner = fs::read_to_string(&owner)?;
        observe(w, obs, "foreignOwnerAfterRefusal", json!(blocked_owner));
        equal(
            w,
            "foreign ownership is preserved",
            blocked_owner.as_str(),
            FOREIGN_OWNER,
        )?;
        let steps = observe_steps(w, obs, &f, "classifierStepsAfterForeignLock")?;
        equal(w, "no classifier was submitted", steps, json!([]))?;
        fs::write(&owner, original_owner)?;

        let reads = run_dir.join("reads");
        let boundary = if cfg!(windows) {
            "incident read contained"
        } else {
            "incident intent E3"
        };
        let cut = cli(w, exe, &["--resume", &run_id], None, Some(boundary))?;
        equal(
            w,
            "cut follows the read intent at the earliest contained launch boundary",
            cut.code,
            75,
        )?;
        let report_path = reads.join("E1.json");
        let status_path = reads.join("E2.json");
        let report_receipt = fs::read(&report_path)?;
        let status_receipt = fs::read(&status_path)?;
        observe(
            w,
            obs,
            "earlierReceiptsAtCut",
            json!({
                "E1": report_receipt,
                "E2": status_receipt
            }),
        );
        let pending = reads.join("E3.pending");
        let too_early = cli(
            w,
            exe,
            &["--resume", &run_id, "--rerun", "read E3"],
            None,
            None,
        )?;
        check(
            w,
            "the interrupted step must first be reported by a resume",
            too_early.code == 1 && too_early.stderr.contains("--rerun must name"),
        )?;
        let missing = cli(w, exe, &["--resume", &run_id], None, None)?;
        equal(
            w,
            "resume reports the unresolved read",
            json!([
                missing.code,
                missing.json["reason"],
                missing.json["stoppedAt"]
            ]),
            json!([2, "unresolved read", "read E3"]),
        )?;
        fs::write(&pending, PARTIAL_RECEIPT)?;
        let resumed = cli(w, exe, &["--resume", &run_id], None, None)?;
        equal(
            w,
            "a partial receipt still stops the read",
            json!([
                resumed.code,
                resumed.json["reason"],
                resumed.json["stoppedAt"]
            ]),
            json!([2, "unresolved read", "read E3"]),
        )?;
        check(
            w,
            "the stop gives the exact rerun command",
            contains(
                &resumed.json["next"],
                &format!(r#"--resume {run_id} --rerun "read E3""#),
            ),
        )?;
        let current_report = fs::read(&report_path)?;
        observe(w, obs, "reportAfterPlainResume", json!(current_report));
        check(
            w,
            "the earlier receipt is retained unchanged",
            current_report == report_receipt,
        )?;
        let logs_receipt_present = reads.join("E3.json").try_exists()?;
        observe(
            w,
            obs,
            "logsReceiptAfterPlainResume",
            json!(logs_receipt_present),
        );
        check(
            w,
            "there is no receipt from a repeated read",
            !logs_receipt_present,
        )?;
        let partial = fs::read_to_string(&pending)?;
        observe(w, obs, "pendingAfterPlainResume", json!(partial));
        equal(
            w,
            "plain resume preserves the partial receipt",
            partial.as_str(),
            PARTIAL_RECEIPT,
        )?;
        let steps = observe_steps(w, obs, &f, "classifierStepsAfterPlainResume")?;
        equal(w, "no classifier was submitted", steps, json!([]))?;
        let locked = lock.try_exists()?;
        observe(w, obs, "lockAfterPlainResume", json!(locked));
        check(w, "the unresolved revision stays locked", locked)?;

        let wrong = cli(
            w,
            exe,
            &["--resume", &run_id, "--rerun", "read E2"],
            None,
            None,
        )?;
        check(
            w,
            "rerun refuses a different step",
            wrong.code == 1 && wrong.stderr.contains("--rerun must name"),
        )?;
        fs::write(w.dir.join("adapter/data/status.txt"), "changed status\n")?;
        fs::write(w.dir.join("adapter/data/logs.txt"), "updated log\n")?;
        let repeat = cli(
            w,
            exe,
            &["--resume", &run_id, "--rerun", "read E3"],
            None,
            None,
        )?;
        equal(
            w,
            "explicit rerun completes the same revision",
            json!([
                repeat.code,
                repeat.json["revision"],
                repeat.json["accepted"]
            ]),
            json!([0, 1, true]),
        )?;
        let locked = lock.try_exists()?;
        observe(w, obs, "lockAfterRerun", json!(locked));
        check(w, "completed rerun releases the incident lock", !locked)?;
        let pending_present = pending.try_exists()?;
        observe(w, obs, "pendingAfterRerun", json!(pending_present));
        check(
            w,
            "the partial pending receipt was discarded",
            !pending_present,
        )?;
        let current_report = fs::read(report_path)?;
        observe(w, obs, "reportAfterRerun", json!(current_report));
        check(
            w,
            "the report receipt is reused",
            current_report == report_receipt,
        )?;
        let current_status = fs::read(status_path)?;
        observe(w, obs, "statusAfterRerun", json!(current_status));
        check(
            w,
            "the completed external read receipt is reused",
            current_status == status_receipt,
        )?;
        let evidence = read_json(result_file(&repeat.json, "evidence")?)?;
        let excerpts: Vec<_> = array(&evidence["items"], "evidence items")?
            .iter()
            .map(|item| &item["excerpt"])
            .collect();
        observe(w, obs, "evidenceAfterRerun", evidence.clone());
        equal(
            w,
            "only the interrupted read collects new evidence",
            json!(excerpts),
            json!(["waiting", "original status", "updated log"]),
        )?;

        let events = read_journal(&run_dir.join("events.jsonl"))?;
        observe(w, obs, "journalAfterRerun", json!(events));
        let reruns: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "rerun")
            .map(|e| &e["step"])
            .collect();
        equal(
            w,
            "the journal records only the named rerun",
            json!(reruns),
            json!(["read E3"]),
        )?;
        let intents: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "read intent")
            .map(|e| json!([e["step"], e["attempt"]]))
            .collect();
        equal(
            w,
            "only the interrupted read gets a second intent",
            json!(intents),
            json!([
                ["read E1", 1],
                ["read E2", 1],
                ["read E3", 1],
                ["read E3", 2]
            ]),
        )?;
        let steps = observe_steps(w, obs, &f, "classifierStepsAfterRerun")?;
        equal(
            w,
            "classification runs once after collection",
            steps,
            json!(["classify"]),
        )
    })
}

fn waiting_fixture(
    w: &World,
    obs: &mut Observations,
    f: &FlowWorld,
    with_logs: bool,
) -> io::Result<PathBuf> {
    let fixture = w.checkout()?.join(FIXTURES);
    let mut answer = read_json(&fixture.join("cases/plain-wait/classification.json"))?;
    answer["gaps"] = json!([]);
    f.answer("classify", &answer)?;

    let adapter_dir = w.dir.join("adapter");
    let data = adapter_dir.join("data");
    fs::create_dir_all(&data)?;
    fs::write(data.join("status.txt"), "original status\n")?;
    let node = node_executable()?;
    let product = fixture.join("product.mjs");
    let mut adapter = json!({"adapterVersion": 1, "product": "Catalog", "owner": "owner", "operations": {
        "status": {"description": "read status", "argv": [node, product, "status"]}
    }});
    if with_logs {
        fs::write(data.join("logs.txt"), "original log\n")?;
        adapter["operations"]["logs"] = json!({"description": "read logs", "argv": [node, product, "logs"], "after": ["status"]});
    }
    let adapter_path = adapter_dir.join("adapter.json");
    write_json(&adapter_path, &adapter)?;
    let input = write_args(w, &adapter_path, "case", "waiting", None)?;
    observe(w, obs, "adapter", adapter);
    observe(w, obs, "args", read_json(&input)?);
    Ok(input)
}

fn write_args(
    w: &World,
    adapter: &Path,
    incident: &str,
    report: &str,
    params: Option<&Value>,
) -> io::Result<PathBuf> {
    let mut args = json!({
        "repo": w.repo, "incident": incident, "adapter": adapter,
        "tmp": w.dir.join("incident"), "report": report,
    });
    if let Some(params) = params {
        args["params"] = params.clone();
    }
    args["models"] = json!({"architect": {"candidates": [
        {"provider": "codex", "model": "fake-architect", "effort": "high"}
    ]}});
    let input = w.dir.join("args.json");
    write_json(&input, &args)?;
    Ok(input)
}

fn copy_flow_fake(w: &World) -> io::Result<PathBuf> {
    let target = w.dir.join("incident-fake-codex.mjs");
    // The shared fake now recognizes any workflow name in the Step header.
    fs::copy(
        w.checkout()?.join("scripts/e2e/fake-codex-flow.mjs"),
        &target,
    )?;
    Ok(target)
}

fn node_executable() -> io::Result<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let search = env::var_os("PATH").unwrap_or_default();
    for dir in env::split_paths(&search) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return real_path(&candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{name} was not found on PATH"),
    ))
}

struct CliResult {
    code: i32,
    json: Value,
    stderr: String,
}

fn cli(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    fake: Option<&Path>,
    cut: Option<&str>,
) -> io::Result<CliResult> {
    let cwd = w.dir.clone();
    let argv: Vec<String> = ["flow", "incident-triage"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    let mut overrides = Vec::new();
    if let Some(fake) = fake {
        overrides.push(("ZODCHI_CODEX_BIN", path_text(fake)?));
    }
    if let Some(cut) = cut {
        overrides.push(("ZODCHI_FLOW_CUT", cut));
    }
    let index = w.commands.len();
    let result = w.command_with_env(exe, &argv, &cwd, &overrides);
    if let Some(entry) = w.commands.get_mut(index) {
        for (name, value) in overrides {
            entry["env"][name] = json!(value);
        }
    }
    let (code, stdout, stderr) = result?;
    Ok(CliResult {
        code,
        json: serde_json::from_str(&stdout).unwrap_or(Value::Null),
        stderr,
    })
}

fn recorded_run(w: &World, obs: &mut Observations) -> io::Result<(String, PathBuf)> {
    let flows = w.zhome.join("flows");
    let id = directory_names(&flows)?
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("no incident run directory was saved"))?;
    observe(w, obs, "runId", json!(id));
    let dir = flows.join(&id);
    Ok((id, dir))
}

fn directory_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| {
            entry?.file_name().into_string().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "fixture file name is not UTF-8")
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn observe_receipt(w: &World, obs: &mut Observations, reads: &Path, id: &str) -> io::Result<Value> {
    let receipt = read_json(&reads.join(format!("{id}.json")))?;
    let result = receipt["result"].clone();
    observe(
        w,
        obs,
        "readReceipt",
        json!({"receiptId": id, "receipt": receipt}),
    );
    Ok(result)
}

fn observe_steps(
    w: &World,
    obs: &mut Observations,
    f: &FlowWorld,
    name: &str,
) -> io::Result<Value> {
    let steps = json!(f.steps()?);
    observe(w, obs, name, steps.clone());
    Ok(steps)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_journal(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn result_file<'a>(result: &'a Value, name: &str) -> io::Result<&'a Path> {
    Ok(Path::new(field(&result["files"], name)?))
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value[name].as_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing string field {name}"),
        )
    })
}

fn array<'a>(value: &'a Value, name: &str) -> io::Result<&'a [Value]> {
    value.as_array().map(Vec::as_slice).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected array for {name}"),
        )
    })
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|actual| actual.contains(text))
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "fixture path is not UTF-8"))
}

fn check(w: &mut World, description: &str, condition: bool) -> io::Result<()> {
    w.assertion(description.to_owned(), condition)
}

fn equal<T: std::fmt::Debug + PartialEq>(
    w: &mut World,
    description: &str,
    actual: T,
    expected: T,
) -> io::Result<()> {
    if actual == expected {
        check(w, description, true)
    } else {
        check(
            w,
            &format!("{description} (got {actual:?}, expected {expected:?})"),
            false,
        )
    }
}
