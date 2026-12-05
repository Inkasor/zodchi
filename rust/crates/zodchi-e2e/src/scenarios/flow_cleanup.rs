use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Map, Value};
use std::{
    fs::{self, File, FileTimes},
    io,
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MATH: &str = "src/math.mjs";
const ARGS: &str = "args-00000000-0000-4000-8000-000000000001.json";
const ARTIFACT_AGE: Duration = Duration::from_secs(48 * 3600);

type Observations = Map<String, Value>;

fn observe_paths(observations: &mut Observations, name: &str, paths: &[&Path]) {
    observations.insert(
        name.into(),
        Value::Array(
            paths
                .iter()
                .map(|file| json!([file, file.exists()]))
                .collect(),
        ),
    );
}

fn observe_args(
    observations: &mut Observations,
    name: &str,
    w: &World,
    args: &Path,
) -> io::Result<()> {
    observations.insert(name.into(), json!([args, fixture_read(&w.dir, args)?]));
    Ok(())
}

fn main_ref(f: &FlowWorld) -> io::Result<String> {
    fixture_read(&f.repo, &f.repo.join(".git/refs/heads/main"))
}

pub fn flow_cleanup_build_cache(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    scenario(
        bin,
        out,
        scratch,
        "flow-cleanup-build-cache",
        "flow-cleanup-build-cache",
        |w, exe, observations| {
            let f = FlowWorld::create(w)?;
            let root = w.zhome.join("flow-cache/fixture/writer");
            write_json(
                &w.zhome.join("flow-checks/fixture/repository.json"),
                &json!({"path": f.repo}),
            )?;
            let old = root.join("target/debug/deps/old");
            let fresh = root.join("target/debug/deps/fresh");
            write(&old, "old artifact")?;
            write(&fresh, "fresh artifact")?;
            age_artifact(&old)?;
            let (_, preview) = flow(w, &f, exe, &["cleanup"], &[])?;
            let item = find_row(&preview, "items", &root, |row| row["kind"] == "build-cache");
            w.assertion(
                "preview counts only the old artifact".into(),
                item["sizeBytes"] == "old artifact".len() as u64,
            )?;
            let (code, _) = flow(w, &f, exe, &["cleanup", "--apply"], &[])?;
            w.assertion("sweep succeeds".into(), code == 0)?;
            w.assertion(
                "sweep keeps fresh artifacts".into(),
                !old.exists() && fresh.exists(),
            )?;
            observe_paths(observations, "buildAfter", &[&old, &fresh]);
            Ok(())
        },
    )
}

pub fn flow_cleanup_under_limit(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    scenario(
        bin,
        out,
        scratch,
        "flow-cleanup-under-limit",
        "flow-cleanup-under-limit",
        |w, exe, observations| {
            let f = FlowWorld::create(w)?;
            let ready = w.dir.join("artifact-path.txt");
            if ready.exists() {
                return Err(io::Error::other(
                    "artifact path already exists before the check",
                ));
            }
            let ready_literal = serde_json::to_string(&ready)?;
            write(
                &f.repo.join("make-old.mjs"),
                format!(
                    r#"
import fs from "node:fs";
import path from "node:path";
const file = path.join(process.cwd(), "target", "debug", "deps", "old");
fs.mkdirSync(path.dirname(file), {{ recursive: true }});
fs.writeFileSync(file, "old artifact");
const old = new Date(Date.now() - 48 * 3600_000);
fs.utimesSync(file, old, old);
fs.writeFileSync({ready_literal}, file);
"#
                ),
            )?;
            git(&f.repo, &["add", "--", "make-old.mjs"])?;
            fixture_commit(&f.repo, &["-qm", "Add cache fixture"])?;
            observations.insert("underBase".into(), json!(main_ref(&f)?));
            provide_approval(&f)?;
            let args = w.dir.join(ARGS);
            f.args(
                &args,
                &json!({"checks": ["node make-old.mjs"], "verify": []}),
            )?;
            observe_args(observations, "packageArgs", w, &args)?;
            let (code, result) = run_package(w, &f, exe, &args, &[])?;
            w.assertion("the check completes".into(), code == 0)?;
            observations.insert("packageHead".into(), json!(main_ref(&f)?));
            let artifact = PathBuf::from(fixture_read(&w.dir, &ready)?);
            w.assertion(
                "the under-limit cache retains its old artifact".into(),
                artifact.exists(),
            )?;
            let checkout = path_field(&result["rounds"][0]["checks"], "checkout")?;
            if !same_path(&artifact, &checkout.join("target/debug/deps/old")) {
                return Err(io::Error::other(
                    "artifact path was not produced by the expected check checkout",
                ));
            }
            observations.insert(
                "artifact".into(),
                json!([ready, artifact, fixture_read(&w.zhome, &artifact)?]),
            );
            let journal = fixture_journal(w, &result)?;
            let sweeps = sweep_events(&journal)?;
            w.assertion("no automatic sweep is journaled".into(), sweeps.is_empty())?;
            observations.insert("underSweeps".into(), json!(sweeps));
            Ok(())
        },
    )
}

pub fn flow_cleanup_interrupted(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    scenario(
        bin,
        out,
        scratch,
        "flow-cleanup-interrupted",
        "flow-cleanup-cut",
        |w, exe, observations| {
            let f = FlowWorld::create(w)?;
            let flows = w.zhome.join("flows");
            let old_id = "old-unreferenced";
            let old = flows.join(old_id);
            write_json(
                &old.join("run.json"),
                &json!({"runId": old_id, "workflow": "code-package"}),
            )?;
            write_events(
                &old,
                &[
                    json!({"kind": "finished", "verdict": "blocked", "at": "2000-01-01T00:00:00.000Z"}),
                ],
            )?;
            write_json(
                &old.join("result.json"),
                &json!({"runId": old_id, "approved": false, "verdict": "blocked"}),
            )?;
            let (code, _) = flow(
                w,
                &f,
                exe,
                &["cleanup", "--journals", "--retention-days", "1", "--apply"],
                &[("ZODCHI_FLOW_CUT", "journal retired")],
            )?;
            w.assertion(
                "cleanup stops immediately after retiring the journal".into(),
                code == 75,
            )?;
            let retired = entries(&flows)?
                .into_iter()
                .find(|path| basename(path).starts_with(".cleanup-"));
            w.assertion(
                "the cut leaves a retirement directory".into(),
                retired.is_some(),
            )?;
            let retired = retired.expect("retirement directory assertion passed");
            w.assertion(
                "the journal was moved into the retirement directory".into(),
                !old.exists() && retired.join("journal/run.json").exists(),
            )?;
            observe_paths(
                observations,
                "retiredMove",
                &[&old, &retired.join("journal/run.json")],
            );
            observations.insert(
                "retiredLock".into(),
                json!(fixture_read(
                    &retired,
                    &retired.join("journal/lock/owner.json")
                )?),
            );
            reclaim(w, &f, exe, observations, "retired-journal", &retired)?;

            provide_approval(&f)?;
            let args = w.dir.join(ARGS);
            f.args(&args, &json!({}))?;
            observe_args(observations, "packageArgs", w, &args)?;
            let (code, _) = run_package(
                w,
                &f,
                exe,
                &args,
                &[("ZODCHI_FLOW_CUT", "check export staging")],
            )?;
            w.assertion("the package stops after exporting the candidate and before publishing the checkout".into(), code == 75)?;
            let run = entries(&flows)?
                .into_iter()
                .find(|path| path.join("run.json").exists())
                .ok_or_else(|| missing("staged run"))?;
            let parent = first_entry(&w.zhome.join("flow-checks"))?;
            let stage = entries(&parent)?
                .into_iter()
                .find(|path| basename(path).starts_with(".p-"));
            w.assertion(
                "the cut leaves an unpublished export in the repository's check directory".into(),
                stage.is_some(),
            )?;
            let stage = stage.expect("stage directory assertion passed");
            w.assertion(
                "the candidate tree is still staged".into(),
                stage.join(MATH).exists() && !parent.join("checkout").exists(),
            )?;
            observe_paths(
                observations,
                "stagePaths",
                &[&stage.join(MATH), &parent.join("checkout")],
            );
            observations.insert("stageRun".into(), json!(basename(&run)));
            observations.insert(
                "stageAlternates".into(),
                json!(fixture_read(
                    &stage,
                    &stage.join(".git/objects/info/alternates")
                )?),
            );
            let head = fixture_read(&stage, &stage.join(".git/HEAD"))?;
            let reference = head
                .trim_end()
                .strip_prefix("ref: ")
                .filter(|name| matches!(*name, "refs/heads/main" | "refs/heads/master"))
                .ok_or_else(|| missing("check snapshot HEAD"))?;
            let oid = fixture_read(&stage, &stage.join(".git").join(reference))?;
            let oid = oid.trim();
            if oid.len() != 40
                || !oid
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(io::Error::other("invalid check snapshot commit"));
            }
            let object = stage.join(".git/objects").join(&oid[..2]).join(&oid[2..]);
            observations.insert(
                "stageCommit".into(),
                json!([head, oid, fs::read(fixture_file(&stage, &object)?)?]),
            );
            observations.insert(
                "stageMath".into(),
                json!(fixture_read(&stage, &stage.join(MATH))?),
            );
            reclaim(w, &f, exe, observations, "check-stage", &stage)?;
            let (code, resumed) = flow(
                w,
                &f,
                exe,
                &["code-package", "--resume", basename(&run)],
                &[],
            )?;
            w.assertion(
                "the interrupted package stages a new checkout and resumes to approval".into(),
                code == 0 && resumed["approved"] == true,
            )?;
            observations.insert("packageHead".into(), json!(main_ref(&f)?));

            let partial = flows.join(".cleanup-partial");
            let evidence = partial.join("journal/events.jsonl");
            let pending = w
                .zhome
                .join("packages/legacy-repo/applications/pending.json");
            let pending_contents = serde_json::to_string(&json!({"runId": "legacy-cut-run"}))?;
            write(&evidence, "remaining journal evidence\n")?;
            write(&pending, &pending_contents)?;
            let (code, protected) = flow(w, &f, exe, &["cleanup", "--claims", "--apply"], &[])?;
            w.assertion(
                "cleanup preserves the unfinished retirement and its possible reference".into(),
                code == 0 && protected["bytesFreed"] == 0,
            )?;
            let kept = find_row(&protected, "kept", &partial, |row| {
                row["kind"] == "retired-journal"
            });
            w.assertion(
                "cleanup reports the unidentified retirement as kept".into(),
                !kept.is_null(),
            )?;
            w.assertion(
                "the partial legacy journal survives".into(),
                fs::read_to_string(&evidence)? == "remaining journal evidence\n",
            )?;
            w.assertion(
                "the pending application receipt survives".into(),
                fs::read_to_string(&pending)? == pending_contents,
            )?;
            observations.insert(
                "partialRecords".into(),
                json!([
                    [evidence, fs::read_to_string(&evidence)?],
                    [pending, fs::read_to_string(&pending)?]
                ]),
            );
            fs::remove_file(pending)?;
            reclaim(w, &f, exe, observations, "retired-journal", &partial)
        },
    )
}

fn reclaim(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    observations: &mut Observations,
    kind: &str,
    file: &Path,
) -> io::Result<()> {
    let (code, preview) = flow(w, f, exe, &["cleanup"], &[])?;
    w.assertion(
        format!("the default cleanup previews the {kind}"),
        code == 0 && preview["bytesFreed"] == 0,
    )?;
    let item = find_row(&preview, "items", file, |row| row["kind"] == kind);
    w.assertion(
        format!("preview reports the size of the {kind}"),
        positive(&item["sizeBytes"]) && !truthy(&item["removed"]) && file.exists(),
    )?;
    let key = if basename(file) == ".cleanup-partial" {
        "partial"
    } else {
        kind
    };
    observe_paths(observations, &format!("before:{key}"), &[file]);
    let (code, applied) = flow(w, f, exe, &["cleanup", "--apply"], &[])?;
    w.assertion(
        format!("apply reports the bytes from the {kind}"),
        code == 0 && applied["bytesFreed"] == item["sizeBytes"],
    )?;
    let row = find_row(&applied, "items", file, |row| row["kind"] == kind);
    w.assertion(
        format!("apply removes the {kind}"),
        truthy(&row["removed"]) && !file.exists(),
    )?;
    observe_paths(observations, &format!("after:{key}"), &[file]);
    Ok(())
}

pub fn flow_cleanup_command(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-cleanup-command";
    scenario(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        git(&f.repo, &["config", "core.autocrlf", "false"])?;
        provide_approval(&f)?;
        let args = w.dir.join(ARGS);
        f.args(&args, &json!({"isolated": true}))?;
        observe_args(observations, "packageArgs", w, &args)?;
        let (code, approved) = run_package(w, &f, exe, &args, &[])?;
        w.assertion(
            "an isolated candidate is approved".into(),
            code == 0 && approved["application"]["status"] == "pending",
        )?;
        let run = approved["runId"].as_str().ok_or_else(|| missing("runId"))?;
        let journal = fixture_journal(w, &approved)?;
        let run = journal
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|&id| id == run)
            .ok_or_else(|| missing("application journal run"))?;
        let reference = f
            .repo
            .join(".git/refs/zodchi/candidates")
            .join(run)
            .join("1");
        let staging_ref = w
            .zhome
            .join("flow-candidates")
            .join(run)
            .join(".git/refs/heads/flow-candidate");
        observations.insert(
            "candidateRefs".into(),
            json!([
                fixture_read(&f.repo, &reference)?,
                fixture_read(&w.zhome, &staging_ref)?
            ]),
        );
        let (code, _) = flow(
            w,
            &f,
            exe,
            &["apply", run],
            &[("ZODCHI_FLOW_CUT", "candidate files")],
        )?;
        w.assertion(
            "application is interrupted after recording its pending receipt".into(),
            code == 75,
        )?;
        let legacy_packages = w.home.join(".zodchi/packages");
        let shared = first_entry(&legacy_packages)?;
        let pending = shared.join("applications/pending.json");
        let claim = shared.join("clamp.json");
        let pending_contents = fs::read_to_string(&pending)?;
        let claim_contents = fs::read_to_string(&claim)?;
        let pending_json: Value = serde_json::from_str(&pending_contents)?;
        w.assertion(
            "the pending receipt points at this run".into(),
            pending_json["runId"] == run,
        )?;
        let claim_json: Value = serde_json::from_str(&claim_contents)?;
        w.assertion(
            "the interrupted application owns the shared claim".into(),
            claim_json["run"] == run && claim_json["status"] == "open",
        )?;

        observations.insert(
            "cutRecords".into(),
            json!([[claim, claim_contents], [pending, pending_contents]]),
        );

        let old = three_days_ago()?;
        let mut events = read_events(&journal)?;
        for event in &mut events {
            if event["kind"] == "finished" {
                event["at"] = json!(old);
            }
        }
        write_events(&journal, &events)?;
        let unused = w.zhome.join("flows/old-unreferenced");
        write_json(
            &unused.join("run.json"),
            &json!({"runId": "old-unreferenced", "workflow": "code-package"}),
        )?;
        write_events(
            &unused,
            &[json!({"kind": "finished", "verdict": "blocked", "at": old})],
        )?;
        write_json(
            &unused.join("result.json"),
            &json!({"approved": false, "verdict": "blocked"}),
        )?;
        let writers = w.zhome.join("flow-writers").join(run);
        write(
            &writers.join("old-writer/node_modules/fixture.js"),
            "export default 1;\n",
        )?;
        let temp_root = w.dir.join("check-temp");
        let temp = temp_root.join(format!("zodchi-flow-{run}-verify-0123abcd"));
        write(&temp.join("left-over"), "interrupted check\n")?;
        let packages = w.zhome.join("packages");
        let stale = packages.join("another-checkout/stale.json");
        let stale_claim =
            json!({"run": "missing-run", "label": "stale", "status": "open", "files": [MATH]});
        write(
            &stale,
            format!(
                r#"{{"run":"missing-run","label":"stale","status":"open","files":["{MATH}"]}}"#
            ),
        )?;

        let check_root = w.zhome.join("flow-checks");
        let cache_root = w.zhome.join("flow-cache");
        let gone = "deleted-repository-fixture";
        let gone_check = check_root.join(gone);
        let gone_cache = cache_root.join(gone);
        write_json(
            &gone_check.join("repository.json"),
            &json!({"path": w.dir.join("deleted-repository"), "lastUsed": old}),
        )?;
        write(&gone_check.join("checkout/payload"), "check cache payload")?;
        let stage = gone_check.join(".p-deadbeef");
        let marker = check_root.join(format!("{gone}.stage-.p-deadbeef"));
        write(&stage.join("payload"), "abandoned stage")?;
        write(&marker, "")?;
        let read_only = gone_check.join("checkout/read-only");
        write(&read_only, "read-only cache file")?;
        #[cfg(windows)]
        {
            let mut permissions = fs::metadata(&read_only)?.permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&read_only, permissions)?;
        }
        write(&gone_cache.join("payload"), "writer cache payload")?;
        let existing = "existing-repository-fixture";
        let existing_check = check_root.join(existing);
        let existing_cache = cache_root.join(existing);
        write_json(
            &existing_check.join("repository.json"),
            &json!({"path": f.repo, "lastUsed": old}),
        )?;
        write(
            &existing_cache.join("payload"),
            "keep existing repository cache",
        )?;

        let temp_path = temp_root.to_string_lossy();
        let env = [
            ("TEMP", temp_path.as_ref()),
            ("TMP", temp_path.as_ref()),
            ("TMPDIR", temp_path.as_ref()),
        ];
        let mut default_env = env.to_vec();
        default_env.push(("ZODCHI_HOME", ""));
        let (code, default_cleanup) = flow(
            w,
            &f,
            exe,
            &["cleanup", "--claims", "--apply"],
            &default_env,
        )?;
        w.assertion(
            "cleanup runs from the default profile while the custom home owns the run".into(),
            code == 0,
        )?;
        let mut default_records = Vec::new();
        for (file, contents) in [(&claim, &claim_contents), (&pending, &pending_contents)] {
            let item = find_row(&default_cleanup, "kept", file, |item| {
                item["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("journal home"))
            });
            let name = basename(file);
            w.assertion(
                format!("the default profile reports {name} without archiving it"),
                !item.is_null(),
            )?;
            w.assertion(
                format!("the default profile preserves {name}"),
                fs::read_to_string(file)? == *contents,
            )?;
            default_records.push(json!([file, fs::read_to_string(file)?]));
        }
        observations.insert("defaultRecords".into(), json!(default_records));

        let flags = ["cleanup", "--journals", "--retention-days", "1", "--claims"];
        let caches = [&gone_check, &gone_cache];
        let leftovers = [&writers, &temp, &unused, &stale];
        let (code, preview) = flow(w, &f, exe, &flags, &env)?;
        w.assertion(
            "the default invocation is a dry run".into(),
            code == 0 && preview["bytesFreed"] == 0,
        )?;
        for file in caches {
            let item = lookup(&preview, file);
            w.assertion(
                "preview reports the deleted repository cache and its size".into(),
                item["kind"] == "check-cache"
                    && positive(&item["sizeBytes"])
                    && !truthy(&item["removed"])
                    && file.exists(),
            )?;
        }
        w.assertion(
            "the existing repository cache is kept".into(),
            lookup(&preview, &existing_check).is_null()
                && lookup(&preview, &existing_cache).is_null(),
        )?;
        w.assertion(
            "preview retains the marker and counts the stage only in its cache".into(),
            marker.exists() && lookup(&preview, &stage).is_null(),
        )?;
        for file in leftovers {
            w.assertion(
                format!("preview lists and keeps {}", basename(file)),
                file.exists() && lookup(&preview, file)["removed"] == false,
            )?;
        }
        w.assertion(
            "the journal referenced by pending.json is ineligible even past retention".into(),
            lookup(&preview, &journal).is_null(),
        )?;

        observe_paths(
            observations,
            "previewPaths",
            &[
                &gone_check,
                &gone_cache,
                &marker,
                &writers,
                &temp,
                &unused,
                &stale,
            ],
        );

        let mut apply_flags = flags.to_vec();
        apply_flags.push("--apply");
        let (code, applied) = flow(w, &f, exe, &apply_flags, &env)?;
        w.assertion(
            "cleanup reports the bytes it reclaimed".into(),
            code == 0 && positive(&applied["bytesFreed"]),
        )?;
        for file in caches {
            w.assertion(
                "apply removes the deleted repository cache".into(),
                truthy(&lookup(&applied, file)["removed"]) && !file.exists(),
            )?;
        }
        w.assertion(
            "cache removal also removes the abandoned stage marker".into(),
            !marker.exists(),
        )?;
        let (code, _) = flow(w, &f, exe, &["cleanup"], &env)?;
        w.assertion(
            "cleanup can scan again after removing the stage marker".into(),
            code == 0,
        )?;
        w.assertion(
            "apply keeps the existing repository cache".into(),
            existing_check.exists() && existing_cache.exists(),
        )?;
        for file in leftovers {
            w.assertion(
                format!("cleanup removes {}", basename(file)),
                !file.exists() && lookup(&applied, file)["removed"] == true,
            )?;
        }
        let destination = path_field(lookup(&applied, &stale), "movedTo")?;
        assert_archive(
            w,
            &packages,
            destination,
            "the stale claim is archived under packages",
        )?;
        let archived_bytes = fs::read_to_string(destination)?;
        let archived: Value = serde_json::from_str(&archived_bytes)?;
        w.assertion(
            "the archived claim retains its contents".into(),
            archived == stale_claim,
        )?;
        w.assertion(
            "the journal and pending application survive cleanup".into(),
            journal.exists() && pending.exists(),
        )?;

        observations.insert("staleArchive".into(), json!([destination, archived_bytes]));
        observe_paths(
            observations,
            "applyPaths",
            &[
                &gone_check,
                &gone_cache,
                &marker,
                &existing_check,
                &existing_cache,
                &writers,
                &temp,
                &unused,
                &stale,
                &journal,
                &pending,
            ],
        );
        let (code, resumed) = flow(w, &f, exe, &["apply", run], &[])?;
        let head = git(&f.repo, &["rev-parse", "HEAD"])?;
        w.assertion(
            "the interrupted application reaches the approved commit".into(),
            code == 0 && resumed["status"] == "applied" && approved["candidate"]["commit"] == head,
        )?;
        observations.insert("appliedHead".into(), json!(head));
        fs::rename(&journal, w.dir.join("retired-journal"))?;
        let shared_records = [
            (&claim, fs::read_to_string(&claim)?),
            (&pending, fs::read_to_string(&pending)?),
        ];
        let (code, shared_preview) = flow(w, &f, exe, &["cleanup", "--claims"], &env)?;
        w.assertion(
            "the custom home can preview its stale shared records".into(),
            code == 0,
        )?;
        let mut preview_records = Vec::new();
        for (file, contents) in &shared_records {
            w.assertion(
                format!(
                    "preview lists and keeps the shared {} after its journal disappears",
                    basename(file)
                ),
                lookup(&shared_preview, file)["removed"] == false
                    && fs::read_to_string(file)? == *contents,
            )?;
            preview_records.push(json!([file, fs::read_to_string(file)?]));
        }
        observations.insert("sharedRecords".into(), json!(preview_records));
        let (code, shared_cleanup) = flow(w, &f, exe, &["cleanup", "--claims", "--apply"], &env)?;
        w.assertion(
            "the owning custom home can archive the stale shared records".into(),
            code == 0,
        )?;
        let mut shared_archives = Vec::new();
        for (file, contents) in shared_records {
            let item = lookup(&shared_cleanup, file);
            w.assertion(
                format!("cleanup archives the shared {}", basename(file)),
                truthy(&item["removed"]) && !file.exists(),
            )?;
            let destination = path_field(item, "movedTo")?;
            assert_archive(
                w,
                &legacy_packages,
                destination,
                "the shared record is archived in the default profile",
            )?;
            let current = fs::read_to_string(destination)?;
            w.assertion(
                "the archived record retains its contents".into(),
                current == contents,
            )?;
            shared_archives.push(json!([destination, current, file.exists()]));
        }
        observations.insert("sharedArchives".into(), json!(shared_archives));

        observations.insert(
            "inspectionGuard".into(),
            json!(if cfg!(windows) { "windows" } else { "unix" }),
        );
        #[cfg(unix)]
        inspection_errors(w, exe, &old, observations)?;
        busy_cache(w, exe, &old, observations)
    })
}

#[cfg(unix)]
fn inspection_errors(
    w: &mut World,
    exe: &Path,
    old: &str,
    observations: &mut Observations,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    *w = w.next_fixture("flow-cleanup-cache-inspection-errors")?;
    let f = FlowWorld::create(w)?;
    let checks = w.zhome.join("flow-checks");
    let caches = w.zhome.join("flow-cache");
    let blocked_record = checks.join("blocked-writer/repository.json");
    let blocked_writer = caches.join("blocked-writer/unreadable");
    let unrelated = checks.join("unrelated-unreadable");
    let target = checks.join("removable-cache");
    for record in [&blocked_record, &target.join("repository.json")] {
        write_json(
            record,
            &json!({"path": w.dir.join("missing"), "lastUsed": old}),
        )?;
    }
    write(&blocked_writer.join("payload"), "unreadable writer cache")?;
    write(&unrelated.join("payload"), "unreadable unrelated cache")?;
    write(&target.join(".p-deadbeef/payload"), "abandoned stage")?;
    let marker = checks.join("removable-cache.stage-.p-deadbeef");
    write(&marker, "")?;
    let mode = |path: &Path, bits| fs::set_permissions(path, fs::Permissions::from_mode(bits));
    mode(&blocked_writer, 0)?;
    let result = (|| {
        mode(&unrelated, 0)?;
        // Privileged processes can still read these directories. Match Node's EACCES probe.
        let denied =
            fs::read_dir(&blocked_writer).is_err_and(|error| error.raw_os_error() == Some(13));
        observations.insert("inspectionDenied".into(), json!(denied));
        if denied {
            let (_, result) = flow(w, &f, exe, &["cleanup", "--apply"], &[])?;
            w.assertion(
                "inspection failures remain reported".into(),
                result["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty()),
            )?;
            w.assertion(
                "an unmeasurable writer cache retains its repository record".into(),
                blocked_record.exists(),
            )?;
            w.assertion(
                "an unrelated unreadable cache does not block removal of a staged cache".into(),
                !target.exists() && !marker.exists(),
            )?;
            observe_paths(
                observations,
                "inspectionPaths",
                &[&blocked_record, &target, &marker],
            );
        }
        Ok(())
    })();
    let restore_writer = mode(&blocked_writer, 0o755);
    let restore_unrelated = mode(&unrelated, 0o755);
    restore_writer?;
    restore_unrelated?;
    result
}

fn busy_cache(
    w: &mut World,
    exe: &Path,
    old: &str,
    observations: &mut Observations,
) -> io::Result<()> {
    const NAME: &str = "flow-cleanup-busy-cache";
    *w = w.next_fixture(NAME)?;
    let mut worker = w.next_fixture(NAME)?;
    w.commands = std::mem::take(&mut worker.commands);
    w.assertions = std::mem::take(&mut worker.assertions);
    worker.flow = true;
    worker.out = w.out.join("cleanup-busy-worker");
    fs::create_dir_all(&worker.out)?;
    let f = FlowWorld::create(w)?;
    let ready = w.dir.join("check-ready");
    let release = w.dir.join("check-release");
    if ready.exists() {
        return Err(io::Error::other(
            "check marker already exists before launch",
        ));
    }
    let ready_literal = serde_json::to_string(&ready)?;
    let release_literal = serde_json::to_string(&release)?;
    write(
        &f.repo.join("wait-check.mjs"),
        format!(
            r#"
import fs from "node:fs";
fs.writeFileSync({ready_literal}, "ready");
const deadline = Date.now() + 45000;
while (!fs.existsSync({release_literal})) {{
  if (Date.now() >= deadline) throw new Error("check timed out");
  await new Promise(resolve => setTimeout(resolve, 25));
}}
"#
        ),
    )?;
    git(&f.repo, &["add", "--", "wait-check.mjs"])?;
    fixture_commit(&f.repo, &["-qm", "Add waiting check"])?;
    observations.insert("busyBase".into(), json!(main_ref(&f)?));
    provide_approval(&f)?;
    write_json(&w.zhome.join("flow.json"), &json!({"cacheLimitGb": 0}))?;
    let args = w.dir.join(ARGS);
    f.args(
        &args,
        &json!({"checks": ["node wait-check.mjs"], "verify": []}),
    )?;
    observe_args(observations, "busyArgs", w, &args)?;
    let mut old_build = None;
    // Use the same fixture-local slot and TEMP overrides for all three calls.
    let completed = thread::scope(|scope| {
        let f = &f;
        let args = &args;
        let running = scope.spawn(move || {
            let result = run_package(&mut worker, f, exe, args, &[]);
            (result, worker.commands)
        });
        let busy_result = (|| {
            // Node's until logs readiness without adding an assertion to the receipt.
            let deadline = Instant::now() + Duration::from_secs(30);
            while !ready.exists() {
                if Instant::now() > deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out waiting for the check holds its slot",
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
            let busy_check = first_entry(&w.zhome.join("flow-checks"))?;
            let busy_cache = w.zhome.join("flow-cache").join(basename(&busy_check));
            let record = busy_check.join("repository.json");
            let saved = fs::read_to_string(&record)?;
            let saved_record: Value = serde_json::from_str(&saved)?;
            w.assertion(
                "checkout publication preserves the repository record".into(),
                row_at(&saved_record, &fs::canonicalize(f.repo.join(".git"))?),
            )?;
            observations.insert(
                "busyRecord".into(),
                json!([ready, fixture_read(&w.dir, &ready)?, record, saved]),
            );
            write_json(
                &record,
                &json!({"path": w.dir.join("missing-repository"), "lastUsed": old}),
            )?;
            write(&busy_cache.join("payload"), "busy cache")?;
            let (code, protected) = flow(w, f, exe, &["cleanup", "--apply"], &[])?;
            observations.insert("busyKeptBefore".into(), busy_sizes(w, &protected)?);
            w.assertion(
                "cleanup runs while the check slot is busy".into(),
                code == 0,
            )?;
            w.assertion(
                "cleanup keeps both directories of a busy cache".into(),
                busy_check.exists() && busy_cache.exists(),
            )?;
            observe_paths(observations, "busyCaches", &[&busy_check, &busy_cache]);
            let path = old_build.insert(busy_cache.join("writer/target/debug/deps/old"));
            write(path, "old build")?;
            age_artifact(path)?;
            let (_, protected) = flow(w, f, exe, &["cleanup", "--apply"], &[])?;
            observations.insert("busyKeptAfter".into(), busy_sizes(w, &protected)?);
            w.assertion(
                "the busy slot protects build artifacts".into(),
                path.exists(),
            )?;
            observe_paths(observations, "busyBuild", &[path]);
            write(&record, saved)
        })();
        let released = write(&release, "release");
        let (completed, mut commands) = running
            .join()
            .map_err(|_| io::Error::other("busy package thread panicked"))?;
        w.commands.append(&mut commands);
        released?;
        busy_result?;
        completed
    })?;
    w.assertion(
        "the over-limit cache is swept after the check".into(),
        !old_build.as_ref().is_some_and(|path| path.exists()),
    )?;
    let (_, result) = completed;
    observations.insert("busyHead".into(), json!(main_ref(&f)?));
    let journal = fixture_journal(w, &result)?;
    let sweeps = sweep_events(&journal)?;
    w.assertion(
        "the automatic sweep records its byte counts".into(),
        sweeps.iter().any(|event| {
            event["bytesBefore"]
                .as_f64()
                .zip(event["bytesAfter"].as_f64())
                .is_some_and(|(before, after)| before > after)
        }),
    )?;
    observe_paths(
        observations,
        "busyAfter",
        &[old_build
            .as_deref()
            .ok_or_else(|| missing("busy artifact"))?],
    );
    let check = first_entry(&w.zhome.join("flow-checks"))?;
    let checkout = fixture_file(&w.zhome, &check.join("checkout"))?;
    observations.insert(
        "busyCheckoutBytes".into(),
        json!([checkout, directory_bytes(&checkout)?]),
    );
    observations.insert("busySweeps".into(), json!(sweeps));
    Ok(())
}

fn directory_bytes(file: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(file)?;
    if meta.is_symlink() {
        return Ok(0);
    }
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    entries(file)?
        .iter()
        .try_fold(0, |total, path| Ok(total + directory_bytes(path)?))
}

fn busy_sizes(w: &World, report: &Value) -> io::Result<Value> {
    let journal = entries(&w.zhome.join("flows"))?
        .into_iter()
        .find(|path| path.join("run.json").is_file())
        .ok_or_else(|| missing("busy run"))?;
    let expected = [
        journal.clone(),
        journal.join("tmp"),
        w.zhome.join("flow-writers").join(basename(&journal)),
    ];
    let mut rows = Vec::new();
    for row in report["kept"]
        .as_array()
        .ok_or_else(|| missing("busy kept rows"))?
    {
        if row["reason"] == "run has a live worker or lock owner" {
            let path = expected
                .iter()
                .find(|path| row_at(row, path))
                .ok_or_else(|| missing("expected busy keep path"))?;
            let path = fixture_file(&w.zhome, path)?;
            rows.push(json!([path, directory_bytes(&path)?]));
        }
    }
    Ok(json!(rows))
}

fn scenario(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    fixture: &str,
    run: impl FnOnce(&mut World, &Path, &mut Observations) -> io::Result<()>,
) -> io::Result<()> {
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let mut observations = Observations::new();
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, fixture) {
        Ok(mut w) => {
            let result = run(&mut w, &exe, &mut observations);
            (result, Some(w.root), w.commands, w.assertions)
        }
        Err(error) => (Err(error), None, vec![], vec![]),
    };
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error) if error.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::create_dir_all(out)?;
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&json!({
            "scenario": id, "root": root, "commands": commands, "assertions": assertions, "verdict": verdict, "observations": observations,
        }))?,
    )?;
    result
}

fn flow(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let slot = w.dir.join("slot");
    let slot_text = slot.to_string_lossy();
    // Cleanup can remove matching run directories beneath TEMP. Keep that scan
    // inside the fixture even for the fixed synthetic ID old-unreferenced.
    let temp = w.dir.join("temp");
    fs::create_dir_all(&temp)?;
    let temp_text = temp.to_string_lossy();
    let mut env = vec![
        ("ZODCHI_CHECK_SLOT_DIR", slot_text.as_ref()),
        ("TEMP", temp_text.as_ref()),
        ("TMP", temp_text.as_ref()),
        ("TMPDIR", temp_text.as_ref()),
    ];
    env.extend_from_slice(extra_env);
    let argv = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let (code, result) = f.command(w, exe, &argv, &env)?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn run_package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args_file: &Path,
    env: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    flow(
        w,
        f,
        exe,
        &["code-package", "--args", &args_file.to_string_lossy()],
        env,
    )
}

fn provide_approval(f: &FlowWorld) -> io::Result<()> {
    let patch = FlowWorld::patch(
        vec![f.modify_from(MATH, STUB, FIXED)?],
        "clamp keeps x in range",
    );
    f.answer("write", &patch)?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

fn write(file: &Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    fs::create_dir_all(file.parent().expect("fixture file has a parent"))?;
    fs::write(file, contents)
}

fn write_json(file: &Path, value: &Value) -> io::Result<()> {
    write(file, serde_json::to_vec(value)?)
}

fn read_events(journal: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(journal.join("events.jsonl"))?
        .trim()
        .split('\n')
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn write_events(journal: &Path, events: &[Value]) -> io::Result<()> {
    let mut text = Vec::new();
    for event in events {
        serde_json::to_writer(&mut text, event)?;
        text.push(b'\n');
    }
    write(&journal.join("events.jsonl"), text)
}

fn age_artifact(path: &Path) -> io::Result<()> {
    let old = SystemTime::now() - ARTIFACT_AGE;
    File::options()
        .write(true)
        .open(path)?
        .set_times(FileTimes::new().set_accessed(old).set_modified(old))
}

fn three_days_ago() -> io::Result<String> {
    const DAY: u64 = 86_400;
    let elapsed = (SystemTime::now() - Duration::from_secs(3 * DAY))
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let mut day = elapsed.as_secs() / DAY;
    let mut year = 1970;
    let leap = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = 365 + leap as u64;
        if day < days {
            break leap;
        }
        day -= days;
        year += 1;
    };
    let days_per_month = [31, 28 + leap as u64, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for days in days_per_month {
        if day < days {
            break;
        }
        day -= days;
        month += 1;
    }
    let hour = elapsed.as_secs() % DAY / 3600;
    let minute = elapsed.as_secs() % 3600 / 60;
    let second = elapsed.as_secs() % 60;
    Ok(format!(
        "{year:04}-{month:02}-{:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        day + 1,
        elapsed.subsec_millis()
    ))
}

fn missing(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("missing {name}"))
}

fn path_field<'a>(value: &'a Value, field: &str) -> io::Result<&'a Path> {
    value[field]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| missing(field))
}

fn fixture_journal(w: &World, result: &Value) -> io::Result<PathBuf> {
    let journal = real_path(path_field(result, "journal")?)?;
    if journal.parent() != Some(real_path(&w.zhome)?.join("flows").as_path())
        || journal.file_name().and_then(|name| name.to_str()) != result["runId"].as_str()
    {
        return Err(io::Error::other(
            "journal resolves outside the fixture flows directory",
        ));
    }
    Ok(journal)
}

fn basename(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

fn first_entry(dir: &Path) -> io::Result<PathBuf> {
    entries(dir)?
        .into_iter()
        .next()
        .ok_or_else(|| missing(&format!("entry in {}", dir.display())))
}

fn same_path(left: &Path, right: &Path) -> bool {
    fn normalize(path: &Path) -> PathBuf {
        real_path(path).unwrap_or_else(|_| {
            let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
            let mut normalized = PathBuf::new();
            for part in absolute.components() {
                if part == Component::ParentDir {
                    normalized.pop();
                } else {
                    normalized.push(part.as_os_str());
                }
            }
            normalized
        })
    }
    let left = normalize(left);
    let right = normalize(right);
    if cfg!(windows) {
        left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

fn row_at(row: &Value, path: &Path) -> bool {
    row["path"]
        .as_str()
        .is_some_and(|value| same_path(Path::new(value), path))
}

fn find_row<'a>(
    report: &'a Value,
    field: &str,
    path: &Path,
    predicate: impl Fn(&Value) -> bool,
) -> &'a Value {
    report[field]
        .as_array()
        .and_then(|items| items.iter().find(|row| predicate(row) && row_at(row, path)))
        .unwrap_or(&Value::Null)
}

fn lookup<'a>(report: &'a Value, path: &Path) -> &'a Value {
    find_row(report, "items", path, |_| true)
}

fn assert_archive(
    w: &mut World,
    packages: &Path,
    destination: &Path,
    message: &str,
) -> io::Result<()> {
    let archive = packages.join(".removed");
    let archived = destination
        .ancestors()
        .skip(1)
        .any(|parent| same_path(parent, &archive));
    w.assertion(message.into(), archived)?;
    if !real_path(destination)?.starts_with(real_path(packages)?.join(".removed")) {
        return Err(io::Error::other(
            "archive destination resolves outside the fixture archive",
        ));
    }
    Ok(())
}

fn positive(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| number > 0.0)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn sweep_events(journal: &Path) -> io::Result<Vec<Value>> {
    Ok(read_events(journal)?
        .into_iter()
        .filter(|event| event["action"] == "build-cache sweep")
        .collect())
}

fn fixture_read(root: &Path, file: &Path) -> io::Result<String> {
    fs::read_to_string(fixture_file(root, file)?)
}

fn fixture_file(root: &Path, file: &Path) -> io::Result<PathBuf> {
    let file = real_path(file)?;
    let root = real_path(root)?;
    if file == root || !file.starts_with(&root) {
        return Err(io::Error::other("cleanup observation outside its fixture"));
    }
    Ok(file)
}
