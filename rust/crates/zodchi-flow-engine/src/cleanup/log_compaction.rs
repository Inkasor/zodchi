//! Archive completed check logs and discard copied artifacts.
use super::*;
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use sha2::{Digest, Sha256};

const INDEX: &str = "compaction.json";

fn archive_root(root: &Path) -> PathBuf {
    root.with_file_name(format!(
        ".{}-archives",
        root.file_name().unwrap_or_default().to_string_lossy()
    ))
}

pub(crate) fn archive_path(root: &Path, relative: &Path) -> PathBuf {
    archive_root(root).join(format!(
        "{}.gz",
        sha256_hex(relative.to_string_lossy().as_bytes())
    ))
}

pub fn read_log(path: &Path) -> io::Result<Vec<u8>> {
    let root = path
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "logs"))
        .or_else(|| path.parent())
        .ok_or_else(|| io::Error::other("log has no parent"))?;
    let relative = path.strip_prefix(root).map_err(io::Error::other)?;
    let (file, compressed) = match File::open(path) {
        Ok(file) => (file, path.extension().is_some_and(|ext| ext == "gz")),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            (File::open(archive_path(root, relative))?, true)
        }
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    if compressed {
        GzDecoder::new(file).read_to_end(&mut bytes)?;
    } else {
        let mut file = file;
        file.read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

pub(super) fn compact_finished(id: &str) -> Result<()> {
    if !journal::is_run_id(id) {
        return Ok(());
    }
    let home = zodchi_home()?;
    let (journal, record) = match open_run(&home, id) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    let _lock = journal.lock()?;
    let run = run_state(&journal, &record, Some(std::process::id()), false)?;
    if !run.finished || run.workers.active || run.unobserved_gateway {
        return Ok(());
    }
    let events = journal.snapshot()?;
    let root = journal.file("logs");
    if checked(&root)?.is_none() {
        return Ok(());
    }
    let mut logs = BTreeSet::new();
    for event in &events {
        collect_logs(event, &root, &mut logs);
    }
    compact(&root, &logs).map_err(|e| GatewayError(format!("{}: {e}", root.display())))
}

fn collect_logs(value: &Value, root: &Path, logs: &mut BTreeSet<PathBuf>) {
    match value {
        Value::Object(object) => {
            if let Some(path) = object.get("log").and_then(Value::as_str) {
                let path = PathBuf::from(path);
                if let Ok(relative) = path.strip_prefix(root) {
                    if relative
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)))
                    {
                        logs.insert(relative.to_path_buf());
                    }
                }
            }
            for value in object.values() {
                collect_logs(value, root, logs);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_logs(value, root, logs);
            }
        }
        _ => {}
    }
}

fn digest(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        hash.update(&buffer[..n]);
    }
    Ok((size, format!("{:x}", hash.finalize())))
}

fn compact(root: &Path, logs: &BTreeSet<PathBuf>) -> io::Result<()> {
    let index_path = root.join(INDEX);
    let previous = match fs::symlink_metadata(&index_path) {
        Ok(meta) if !linked(&meta) && meta.is_file() => {
            Some(serde_json::from_slice::<Value>(&fs::read(&index_path)?)?)
        }
        Ok(_) => return Err(io::Error::other("invalid compaction index")),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if previous
        .as_ref()
        .is_none_or(|index| !index["removals"].is_array())
    {
        let archive_dir = archive_root(root);
        fs::create_dir_all(&archive_dir)?;
        if linked(&fs::symlink_metadata(&archive_dir)?) {
            return Err(io::Error::other("archive directory is linked"));
        }
        let mut rows = Vec::new();
        let mut removals = Vec::new();
        // Older indexes were written before removal. Preserve any already
        // removed raw logs by adopting their verified sibling archives first.
        if let Some(entries) = previous
            .as_ref()
            .and_then(|index| index["entries"].as_array())
        {
            for row in entries.iter().filter(|row| row["kind"] == "log") {
                let relative = Path::new(
                    row["path"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("invalid legacy log"))?,
                );
                if !relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                    || !logs.contains(relative)
                {
                    return Err(io::Error::other("invalid legacy log path"));
                }
                if root.join(relative).exists() {
                    continue;
                }
                let old = Path::new(
                    row["archive"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("missing legacy archive"))?,
                );
                if !old.components().all(|c| matches!(c, Component::Normal(_))) {
                    return Err(io::Error::other("invalid legacy archive path"));
                }
                let old = root.join(old);
                let meta = checked(&old)
                    .map_err(|e| io::Error::other(e.to_string()))?
                    .ok_or_else(|| io::Error::other("missing legacy archive"))?;
                if !meta.is_file() {
                    return Err(io::Error::other("invalid legacy archive"));
                }
                let mut decoded = Vec::new();
                GzDecoder::new(File::open(&old)?).read_to_end(&mut decoded)?;
                if row["sizeBytes"].as_u64() != Some(decoded.len() as u64)
                    || row["sha256"].as_str() != Some(sha256_hex(&decoded).as_str())
                {
                    return Err(io::Error::other("invalid legacy archive digest"));
                }
                let archive = archive_path(root, relative);
                match fs::hard_link(&old, &archive) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                let meta = fs::symlink_metadata(&archive)?;
                if linked(&meta) || !meta.is_file() {
                    return Err(io::Error::other("invalid retained archive"));
                }
                let mut retained = Vec::new();
                GzDecoder::new(File::open(&archive)?).read_to_end(&mut retained)?;
                if retained != decoded {
                    return Err(io::Error::other("retained archive differs"));
                }
                let mut updated = row.clone();
                updated["archive"] = json!(archive.to_string_lossy());
                rows.push(updated);
            }
        }
        walk(root, root, logs, &mut rows, &mut removals)?;
        let pending: Vec<_> = removals.iter().map(|(path, directory)| json!({"path": path.strip_prefix(root).unwrap().to_string_lossy(), "directory": directory})).collect();
        let index =
            serde_json::to_vec_pretty(&json!({"version":2, "entries":rows, "removals":pending}))?;
        let staging = archive_dir.join(format!("index-{}.tmp", journal::new_run_id()));
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        output.write_all(&index)?;
        output.sync_all()?;
        drop(output);
        let published = if previous.is_some() {
            fs::rename(&staging, &index_path)
        } else {
            fs::hard_link(&staging, &index_path)
        };
        let _ = fs::remove_file(&staging);
        published?;
    }
    let meta = fs::symlink_metadata(&index_path)?;
    if linked(&meta) || !meta.is_file() {
        return Err(io::Error::other("invalid compaction index"));
    }
    let index: Value = serde_json::from_slice(&fs::read(&index_path)?)?;
    let Some(removals) = index["removals"].as_array() else {
        return Ok(());
    };
    for entry in removals {
        let relative = Path::new(
            entry["path"]
                .as_str()
                .ok_or_else(|| io::Error::other("invalid removal"))?,
        );
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(io::Error::other("invalid removal path"));
        }
        let path = root.join(relative);
        let mut ancestor = root.to_path_buf();
        if let Some(parent) = relative.parent() {
            for component in parent.components() {
                ancestor.push(component.as_os_str());
                match fs::symlink_metadata(&ancestor) {
                    Ok(meta) if linked(&meta) || !meta.is_dir() => {
                        return Err(io::Error::other("linked removal ancestor"))
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => break,
                    Err(error) => return Err(error),
                }
            }
        }
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        if logs.contains(relative) {
            let archive = archive_path(root, relative);
            let archive_meta = fs::symlink_metadata(&archive)?;
            if linked(&archive_meta) || !archive_meta.is_file() {
                return Err(io::Error::other("invalid retained archive"));
            }
            let mut decoded = Vec::new();
            GzDecoder::new(File::open(archive)?).read_to_end(&mut decoded)?;
            let (size, hash) = digest(&path)?;
            if decoded.len() as u64 != size || sha256_hex(&decoded) != hash {
                return Err(io::Error::other("retained archive does not match log"));
            }
        }
        if entry["directory"] == true {
            fs::remove_dir(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn walk(
    root: &Path,
    dir: &Path,
    logs: &BTreeSet<PathBuf>,
    rows: &mut Vec<Value>,
    removals: &mut Vec<(PathBuf, bool)>,
) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let relative = path.strip_prefix(root).expect("entry under root");
        if relative == Path::new(INDEX) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        let name = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if linked(&meta) {
            rows.push(json!({"path":name, "kind":"link"}));
            #[cfg(windows)]
            let directory = {
                use std::os::windows::fs::MetadataExt;
                meta.file_attributes() & 0x10 != 0
            };
            #[cfg(not(windows))]
            let directory = false;
            removals.push((path, directory));
        } else if meta.is_dir() {
            walk(root, &path, logs, rows, removals)?;
            if !logs.iter().any(|log| log.starts_with(relative)) {
                removals.push((path, true));
            }
        } else if meta.is_file() {
            let (size, sha256) = digest(&path)?;
            if logs.contains(relative) {
                let archive = archive_path(root, relative);
                if !archive.exists() {
                    let staging =
                        archive_root(root).join(format!("archive-{}.tmp", journal::new_run_id()));
                    let mut input = File::open(&path)?;
                    let output = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&staging)?;
                    let mut encoder = GzEncoder::new(output, Compression::default());
                    io::copy(&mut input, &mut encoder)?;
                    encoder.finish()?.sync_all()?;
                    let result = fs::hard_link(&staging, &archive);
                    let _ = fs::remove_file(&staging);
                    if let Err(error) = result {
                        if error.kind() != ErrorKind::AlreadyExists {
                            return Err(error);
                        }
                    }
                }
                let archive_meta = fs::symlink_metadata(&archive)?;
                if linked(&archive_meta) || !archive_meta.is_file() {
                    return Err(io::Error::other("invalid archive"));
                }
                let mut decoded = Vec::new();
                GzDecoder::new(File::open(&archive)?).read_to_end(&mut decoded)?;
                if decoded.len() as u64 != size || sha256_hex(&decoded) != sha256 {
                    return Err(io::Error::other("archive does not match log"));
                }
                rows.push(json!({"path":name, "kind":"log", "archive":archive.to_string_lossy(), "sizeBytes":size, "compressedBytes":fs::metadata(&archive)?.len(), "sha256":sha256}));
            } else {
                rows.push(
                    json!({"path":name, "kind":"artifact", "sizeBytes":size, "sha256":sha256}),
                );
            }
            removals.push((path, false));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("log-compaction-{}", journal::new_run_id()));
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(path).unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
            let _ = fs::remove_dir_all(archive_root(&self.0));
        }
    }

    #[test]
    fn compresses_and_reads_full_log_once() {
        let f = Fixture::new();
        let path = f.0.join("check.log");
        let content = b"complete output\nsecond line\n";
        fs::write(&path, content).unwrap();
        let logs = BTreeSet::from([PathBuf::from("check.log")]);
        compact(&f.0, &logs).unwrap();
        assert_eq!(read_log(&path).unwrap(), content);
        assert_eq!(
            read_log(&archive_path(&f.0, Path::new("check.log"))).unwrap(),
            content
        );
        let index = fs::read(f.0.join(INDEX)).unwrap();
        compact(&f.0, &logs).unwrap();
        assert_eq!(fs::read(f.0.join(INDEX)).unwrap(), index);
    }

    #[test]
    fn archive_collision_and_interrupted_removal_are_safe() {
        let f = Fixture::new();
        let log = f.0.join("check.log");
        fs::write(&log, b"original output\n").unwrap();
        fs::write(f.0.join("check.log.gz"), b"copied artifact").unwrap();
        let logs = BTreeSet::from([PathBuf::from("check.log")]);
        compact(&f.0, &logs).unwrap();
        assert_eq!(read_log(&log).unwrap(), b"original output\n");
        let index: Value = serde_json::from_slice(&fs::read(f.0.join(INDEX)).unwrap()).unwrap();
        assert!(index["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["path"] == "check.log.gz" && row["kind"] == "artifact"));
        // Recreate pending entries to model interruption after the index was published.
        fs::write(&log, b"original output\n").unwrap();
        fs::write(f.0.join("check.log.gz"), b"copied artifact").unwrap();
        compact(&f.0, &logs).unwrap();
        assert!(!log.exists());
        assert!(!f.0.join("check.log.gz").exists());
        assert_eq!(read_log(&log).unwrap(), b"original output\n");
    }

    #[test]
    fn resumes_legacy_index_after_partial_removal() {
        let f = Fixture::new();
        let log = f.0.join("check.log");
        let old_archive = f.0.join("check.log.gz");
        let content = b"retained output\n";
        let mut encoder =
            GzEncoder::new(File::create(&old_archive).unwrap(), Compression::default());
        encoder.write_all(content).unwrap();
        encoder.finish().unwrap();
        fs::write(f.0.join("artifact"), b"discard").unwrap();
        let rows = json!({"version":1, "entries":[{"path":"check.log", "kind":"log", "archive":"check.log.gz", "sizeBytes":content.len(), "sha256":sha256_hex(content)}]});
        fs::write(f.0.join(INDEX), rows.to_string()).unwrap();
        let logs = BTreeSet::from([PathBuf::from("check.log")]);
        compact(&f.0, &logs).unwrap();
        assert_eq!(read_log(&log).unwrap(), content);
        assert!(!old_archive.exists());
        assert!(!f.0.join("artifact").exists());
        compact(&f.0, &logs).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn artifact_tree_records_links_without_following_them() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;
        let f = Fixture::new();
        let outside = f.0.with_extension("outside");
        fs::write(&outside, b"outside").unwrap();
        fs::create_dir(f.0.join("artifact")).unwrap();
        fs::write(f.0.join("artifact/data"), b"payload").unwrap();
        symlink(&outside, f.0.join("artifact/link")).unwrap();
        fs::write(f.0.join("check.log"), b"log output").unwrap();
        symlink(&outside, f.0.join("check.log.gz")).unwrap();
        let logs = BTreeSet::from([PathBuf::from("check.log")]);
        compact(&f.0, &logs).unwrap();
        assert_eq!(read_log(&f.0.join("check.log")).unwrap(), b"log output");
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        let index: Value = serde_json::from_slice(&fs::read(f.0.join(INDEX)).unwrap()).unwrap();
        assert!(index["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["path"] == "artifact/link" && row["kind"] == "link"));
        assert!(!f.0.join("artifact").exists());
        assert!(outside.exists());
        fs::remove_file(outside).unwrap();
    }
}

#[cfg(test)]
mod cleanup_tests_remaining {
    #[cfg(windows)]
    use super::super::cleanup_tests::create_junction;
    use super::super::cleanup_tests::{planned, Fixture, OLD};
    use super::super::*;

    #[test]
    fn only_finished_runs_lose_writer_and_check_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        f.run(
            "waiting",
            json!({}),
            json!({"kind":"waiting", "reason":"outside claim"}),
        );
        f.expired("open-claim");
        f.json(
            "flows/open-claim/result.json",
            json!({"claimLeftOpen":"claim.json"}),
        );
        for id in ["finished", "waiting", "open-claim"] {
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flows/{id}/tmp/scratch"), b"scratch");
            let temp = f.temp.join(format!("zodchi-flow-{id}-verify-0123abcd"));
            fs::create_dir(&temp).unwrap();
            fs::write(temp.join("output"), b"temporary").unwrap();
        }
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 26);
        assert_eq!(report.items.len(), 3);
        assert!(report
            .items
            .iter()
            .all(|item| item.removed && item.run.as_deref() == Some("finished")));
        assert!(f.home.join("flow-writers/waiting").is_dir());
        assert!(f.home.join("flow-writers/open-claim").is_dir());
        assert!(f.home.join("flows/waiting/tmp").is_dir());
        assert!(f.temp.join("zodchi-flow-waiting-verify-0123abcd").is_dir());
        assert!(f.home.join("flows/finished/events.jsonl").is_file());
    }

    #[test]
    fn a_finished_event_without_a_result_keeps_scratch_and_journal() {
        let f = Fixture::new();
        let id = "unfinished-result";
        f.run(
            id,
            json!({}),
            json!({"kind":"finished", "verdict":"blocked", "at":OLD}),
        );
        let writer = f.file("flow-writers/unfinished-result/writer/payload", b"writer");
        let candidate = f.file("flow-candidates/unfinished-result/payload", b"candidate");
        let scratch = f.file("flows/unfinished-result/tmp/payload", b"scratch");

        clean_finished(&f.home, &f.temp, id).unwrap();
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        for path in [
            writer,
            candidate,
            scratch,
            f.home.join("flows/unfinished-result/run.json"),
        ] {
            assert!(path.is_file(), "{}", path.display());
        }
    }

    #[test]
    fn cleanup_keeps_local_gateway_evidence_until_the_attempt_is_observed() {
        let f = Fixture::new();
        let id = "pending-answer";
        f.expired(id);
        let (mut journal, _) = Journal::open(&f.home, id).unwrap();
        journal.load().unwrap();
        let key = "flow-pending-answer-write";
        journal
            .append(json!({
                "kind": "intent", "step": "write", "attempt": 1, "key": key,
                "effect": "gateway job", "executor": "local-gateway",
            }))
            .unwrap();
        let writer = f.file("flow-writers/pending-answer/writer/payload", b"writer");
        let cleanup = || Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        clean_finished(&f.home, &f.temp, id).unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(writer.is_file() && journal.dir.is_dir());

        journal
            .append(json!({
                "kind": "done", "step": "write", "attempt": 1, "key": key, "result": {},
            }))
            .unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!writer.exists() && !journal.dir.exists());
    }

    #[test]
    fn automatic_cleanup_records_failures_and_preserves_the_finished_state() {
        let f = Fixture::new();
        f.expired("finished");
        f.json(
            "flows/finished/worker.json",
            json!({"pid":std::process::id()}),
        );
        let writer = f.file("flow-writers/finished", b"not a workspace directory");
        f.file("flows/finished/tmp/scratch", b"scratch");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(writer.is_file());
        assert!(!f.home.join("flows/finished/tmp").exists());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        assert_eq!(
            journal::last_state_event(&events).unwrap()["kind"],
            "finished"
        );
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 7);
        assert_eq!(cleanup["errors"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn automatic_cleanup_records_an_unreadable_worker_receipt_and_keeps_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        f.file("flows/finished/worker.json", b"broken receipt");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(marker.is_file());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 0);
        assert!(cleanup["errors"][0]
            .as_str()
            .unwrap()
            .contains("worker.json"));
    }

    #[test]
    fn candidates_require_application_or_expiry_and_no_unfinished_successor() {
        let f = Fixture::new();
        for id in ["applied", "expired", "source", "approved", "recent"] {
            f.expired(id);
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        f.json("flows/approved/result.json", json!({"approved":true}));
        f.run(
            "recent",
            json!({}),
            json!({"kind":"finished", "verdict":"changes_requested", "at":iso()}),
        );
        f.run(
            "successor",
            json!({"inputs":{"args":{"sourceRun":"source"}}}),
            json!({"kind":"waiting"}),
        );
        let (mut journal, _) = Journal::open(&f.home, "applied").unwrap();
        journal.load().unwrap();
        journal
            .append(json!({"kind":"application finished", "result":{"status":"applied"}}))
            .unwrap();
        let report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for (id, remove) in [
            ("applied", true),
            ("expired", true),
            ("source", false),
            ("approved", false),
            ("recent", false),
        ] {
            assert_eq!(
                planned(&report, &journal::candidate_workspace(&f.home, id)),
                remove,
                "{id}"
            );
        }
    }

    #[test]
    fn journals_need_explicit_retention_and_are_protected_by_each_reference() {
        let f = Fixture::new();
        for id in ["claimed", "pending", "source", "child", "unreferenced"] {
            f.expired(id);
        }
        f.run(
            "successor",
            json!({"sourceRun":"source"}),
            json!({"kind":"child intent", "runId":"child"}),
        );
        f.json(
            "packages/checkout/done.json",
            json!({"run":"claimed", "status":"done"}),
        );
        f.json(
            "packages/checkout/applications/pending.json",
            json!({"runId":"pending"}),
        );
        f.run(
            "approved",
            json!({"isolated":true}),
            json!({"kind":"finished", "verdict":"approved", "at":OLD}),
        );
        f.json("flows/approved/result.json", json!({"approved":true}));
        assert!(f.report(Options::default()).items.is_empty());
        let report = f.report(Options {
            journals: true,
            apply: true,
            retention_days: 1,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].path, f.home.join("flows/unreferenced"));
        assert!(report.items[0].removed);
        for id in ["claimed", "pending", "source", "child", "approved"] {
            assert!(f.home.join("flows").join(id).is_dir(), "{id}");
        }
    }

    #[test]
    fn cleanup_finishes_journal_retirement_after_the_rename() {
        let f = Fixture::new();
        f.expired("expired");
        let (journal, _) = Journal::open(&f.home, "expired").unwrap();
        let mut lock = journal.lock().unwrap();
        let retired = retire_journal(&f.home, "expired", &mut lock).unwrap();
        drop(lock);
        assert!(!journal.dir.exists());
        assert!(retired.join("journal/run.json").exists());

        let options = || Options {
            apply: true,
            ..Options::default()
        };
        for (path, value) in [
            ("packages/repo/claim.json", json!({"run":"expired"})),
            (
                "packages/repo/applications/pending.json",
                json!({"runId":"expired"}),
            ),
        ] {
            let reference = f.json(path, value);
            let report = f.report(Options {
                claims: true,
                ..options()
            });
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            assert!(report.items.is_empty());
            assert_eq!(report.kept.len(), 1);
            assert_eq!(report.kept[0].path, retired);
            assert!(retired.is_dir() && reference.is_file());
            fs::remove_file(reference).unwrap();
        }

        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].kind.name(), "retired-journal");
        let bytes = preview.items[0].bytes;
        assert!(bytes > 0);
        assert!(retired.is_dir());
        let applied = f.report(options());
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(applied.items[0].removed);
        assert!(!retired.exists());
    }

    #[test]
    fn cleanup_preserves_legacy_retirement_with_a_shared_pending_receipt() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let record = custom.json(
            "flows/.cleanup-legacy/journal/run.json",
            json!({"runId":"old"}),
        );
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(protected.items.is_empty() && record.is_file() && pending.is_file());
        assert_eq!(protected.kept[0].kind.name(), "retired-journal");

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert!(reclaimed.items[0].removed && !record.exists());
    }

    #[test]
    fn cleanup_preserves_an_unidentified_legacy_retirement_and_its_possible_reference() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let remaining = custom.file(
            "flows/.cleanup-partial/journal/events.jsonl",
            b"remaining journal evidence\n",
        );
        let interrupted_before_move = custom.home.join("flows/.cleanup-empty");
        fs::create_dir(&interrupted_before_move).unwrap();
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        record_package_home(&custom.home, &packages, "old").unwrap();
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(remaining.is_file() && pending.is_file());
        assert!(protected
            .kept
            .iter()
            .any(|item| item.kind == Kind::RetiredJournal));
        assert_eq!(protected.items.len(), 1);
        assert_eq!(protected.items[0].path, interrupted_before_move);
        assert!(protected.items[0].removed);

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert_eq!(reclaimed.items.len(), 1);
        assert_eq!(
            reclaimed.freed,
            b"remaining journal evidence\n".len() as u64
        );
        assert!(reclaimed.items[0].removed && !remaining.exists());
    }

    #[test]
    fn check_cache_keeps_busy_and_existing_repositories() {
        let f = Fixture::new();
        let missing = f.root.join("missing-repository");
        let live = f.root.join("live-repository");
        fs::create_dir(&live).unwrap();
        for (slug, repo) in [("busy", &missing), ("gone", &missing), ("live", &live)] {
            f.json(
                &format!("flow-checks/{slug}/repository.json"),
                json!({"path": repo}),
            );
            f.file(&format!("flow-cache/{slug}/payload"), b"cache");
        }
        let report = f.report_with_slot(
            Options {
                apply: true,
                ..Options::default()
            },
            || Ok(vec![json!({"repoSlug":"busy"})]),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for slug in ["busy", "live"] {
            assert!(f.home.join("flow-checks").join(slug).exists());
            assert!(f.home.join("flow-cache").join(slug).exists());
        }
        assert!(!f.home.join("flow-checks/gone").exists());
        assert!(!f.home.join("flow-cache/gone").exists());
    }

    #[test]
    fn cleanup_removes_abandoned_check_stages_while_preserving_a_live_repository() {
        let f = Fixture::new();
        let live = f.file("flow-checks/live/.p-0123abcd/input", b"live stage");
        let abandoned = f.file("flow-checks/other/.p-deadbeef/input", b"old stage");
        let legacy = f.file("flow-checks/.p-0123abcd/input", b"old layout");
        let checkout = f.file("flow-checks/other/checkout/record", b"published checkout");
        let parked = f.file("flow-checks/other.cache/.p-0123abcd/input", b"parked cache");
        let options = || Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options(), || {
            Ok(vec![
                json!({"repoSlug":"unrelated"}),
                json!({"repoSlug":"live"}),
            ])
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].kind.name(), "check-stage");
        assert_eq!(report.freed, 9);
        assert!(!abandoned.exists());
        assert!(live.exists() && legacy.exists());

        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid);
        let old_receipt = f.json("locks/check-slot.json", json!({"pid":pid, "start":start}));
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!live.exists() && legacy.exists());

        fs::remove_file(old_receipt).unwrap();
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!legacy.exists());
        assert!(checkout.exists() && parked.exists());
    }

    #[test]
    fn cleanup_rechecks_the_check_slot_before_removing_a_stage() {
        let f = Fixture::new();
        let stage = f.file("flow-checks/repo/.p-deadbeef/input", b"candidate tree");
        let scanned = std::cell::Cell::new(false);
        let options = Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options, || {
            Ok(if scanned.replace(true) {
                vec![json!({"repoSlug":"repo"})]
            } else {
                Vec::new()
            })
        });
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("the repository holds the check slot")));
        assert!(!report.items[0].removed && stage.exists());
        assert_eq!(report.freed, 0);
    }

    #[test]
    fn claim_archival_takes_over_a_dead_owner_and_keeps_a_live_one() {
        let f = Fixture::new();
        let claim = f.json(
            "packages/repo/claim.json",
            json!({"run":"missing","status":"open"}),
        );
        let repo = claim.parent().unwrap();
        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid).unwrap();
        let mut guard = ClaimLock::acquire(repo).unwrap();
        guard.owner.file.rewind().unwrap();
        let written: Value = serde_json::from_reader(&guard.owner.file).unwrap();
        assert_eq!(written["pid"], pid);
        assert_eq!(written["start"], start);
        drop(guard);

        let lock = repo.join(".lock");
        fs::create_dir(&lock).unwrap();
        let identity = claim_lock_identity(&fs::symlink_metadata(&lock).unwrap());
        let receipt = |start: &str| json!({"pid":pid, "start":start, "directory":identity});
        f.json("packages/repo/.cleanup-claim-owner", receipt(&start));
        let options = || Options {
            claims: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options());
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains(&format!("held by pid {pid}"))));
        assert!(claim.is_file() && lock.is_dir());

        #[cfg(unix)]
        {
            // Model a fork holding a duplicate descriptor during the live-owner refusal.
            let file = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            file.try_lock().unwrap();
            let inherited = file.try_clone().unwrap();
            let attempt = ClaimLock::acquire_directory(repo, ClaimReceiptLease { file }).unwrap();
            assert!(matches!(attempt, ClaimLockAttempt::Busy(_)));
            let next = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            next.try_lock().unwrap();
            next.unlock().unwrap();
            drop(inherited);
        }

        // The old process is gone even though its pid now identifies this test.
        f.json(
            "packages/repo/.cleanup-claim-owner",
            receipt("previous start"),
        );
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let moved = report.items[0].moved_to.as_ref().unwrap();
        assert!(moved.is_file());
        assert!(!claim.exists() && !lock.exists());
    }

    #[test]
    fn a_scratch_scan_failure_only_defers_the_affected_journal() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let broken = f.file("flow-candidates/blocked-scratch", b"expected a directory");
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.iter().any(|e| e.contains("blocked-scratch")));
        assert!(report
            .kept
            .iter()
            .any(|item| item.path == journal && item.reason == SCRATCH_INCOMPLETE));
        assert!(journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        fs::remove_file(broken).unwrap();
        let checkout = f.file("flow-candidates/blocked-scratch/payload", b"checkout");
        let retry = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(!checkout.exists() && !journal.exists());
    }

    #[test]
    fn a_failed_scratch_removal_keeps_its_journal_until_cleanup_can_retry() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let payload = f.file("flow-writers/blocked-scratch/payload", b"writer");
        let writer = payload.parent().unwrap();
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            ..Options::default()
        };
        let mut report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(planned(&report, writer) && planned(&report, &journal));

        #[cfg(windows)]
        let busy = {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow metadata reads, but prevent deletion while this handle is open.
            OpenOptions::new()
                .read(true)
                .share_mode(0x3)
                .open(&payload)
                .unwrap()
        };
        #[cfg(not(windows))]
        let saved = {
            // Make the removal fail after the scan, independent of permissions or test user.
            let saved = f.root.join("saved-writer");
            fs::rename(writer, &saved).unwrap();
            fs::write(writer, b"expected a directory").unwrap();
            saved
        };

        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        apply(
            &f.home,
            None,
            &options,
            now_ms() - 14 * DAY_MS,
            &mut report,
            &|| Ok(Vec::new()),
        );
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors.iter().any(|e| e.contains(SCRATCH_INCOMPLETE)));
        assert!(writer.exists() && journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        #[cfg(windows)]
        drop(busy);
        #[cfg(not(windows))]
        {
            fs::remove_file(writer).unwrap();
            fs::rename(saved, writer).unwrap();
        }
        let retry = f.report(options);
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(retry
            .items
            .iter()
            .any(|item| item.path == writer && item.removed));
        assert!(!writer.exists() && !journal.exists());
    }

    #[test]
    fn worker_receipt_and_run_lock_prevent_apply_even_after_finished() {
        let f = Fixture::new();
        let pid = std::process::id();
        for (id, receipt) in [("worker", "worker.json"), ("lock-owner", "lock/owner.json")] {
            f.expired(id);
            f.json(&format!("flows/{id}/{receipt}"), json!({"pid":pid}));
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        let report = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert_eq!(
            report
                .kept
                .iter()
                .filter(|item| item.reason == LIVE)
                .count(),
            6
        );
    }

    #[test]
    fn old_dev_builds_are_pruned_around_the_selection_and_live_executable() {
        let f = Fixture::new();
        let commits: Vec<_> = ["a", "b", "c", "d", "e"].map(|c| c.repeat(40)).into();
        let paths: Vec<_> = commits
            .iter()
            .map(|commit| f.file(&format!("dev-builds/{commit}/bin/zodchi"), b"build"))
            .collect();
        f.json("dev-current.json", json!({"sourceCommit":commits[3]}));
        f.run(
            "pinned",
            json!({"buildCommit":commits[1]}),
            json!({"kind":"finished"}),
        );
        f.json("flows/pinned/result.json", json!({"approved":false}));
        f.run("running", json!({}), json!({"kind":"submitted"}));
        f.json(
            "flows/running/worker.json",
            json!({"pid":std::process::id(), "executable":paths[2].display().to_string()}),
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!paths[0].exists());
        assert!(paths[1..].iter().all(|path| path.is_file()));
    }

    #[test]
    fn stale_claims_and_pending_are_archived_without_changing_live_claims() {
        let f = Fixture::new();
        f.run("waiting", json!({}), json!({"kind":"waiting"}));
        let live = f.json(
            "packages/repo/live.json",
            json!({"run":"waiting", "status":"open"}),
        );
        let missing = f.json(
            "packages/repo/stale.json",
            json!({"run":"gone", "status":"open"}),
        );
        let legacy = f.json(
            "packages/repo/legacy.json",
            json!({"label":"legacy", "files":[], "status":"open"}),
        );
        let backup = f.file("packages/repo/legacy.json.bak-old", b"original");
        let pending = f.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"gone"}),
        );
        let report = f.report(Options {
            apply: true,
            claims: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 3);
        assert_eq!(report.freed, 0);
        for path in [missing, legacy, pending] {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(
                item.removed
                    && archive.starts_with(f.home.join("packages/.removed"))
                    && archive.is_file()
            );
        }
        assert!(live.is_file() && backup.is_file());
    }

    #[test]
    fn shared_package_records_require_evidence_of_their_journal_home() {
        let f = Fixture::new();
        let packages = f.home.join(PACKAGES);
        let other_home = f.root.join("custom-home");
        fs::create_dir(&other_home).unwrap();
        record_package_home(&f.home, &packages, "known-missing").unwrap();
        record_package_home(&other_home, &packages, "other-home").unwrap();
        record_package_home(&f.home, &packages, "conflicting").unwrap();
        record_package_home(&other_home, &packages, "conflicting").unwrap();

        let owned_claim = f.json("packages/owned/claim.json", json!({"run":"known-missing"}));
        let owned_pending = f.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"known-missing"}),
        );
        let ambiguous_claim = f.json("packages/older/claim.json", json!({"run":"older-id"}));
        let ambiguous_pending = f.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-id"}),
        );
        let foreign = f.json("packages/other/claim.json", json!({"run":"other-home"}));
        let conflicting = f.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting"}),
        );
        let legacy = f.json(
            "packages/older/no-id.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let report = collect(
            &f.home,
            &f.temp,
            Some(&packages),
            &Options {
                apply: true,
                claims: true,
                ..Options::default()
            },
            || Ok(Vec::new()),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for removed in [owned_claim, owned_pending, legacy] {
            assert!(!removed.exists());
            let moved = report
                .items
                .iter()
                .find(|item| item.path == removed)
                .unwrap();
            assert!(moved.removed && moved.moved_to.as_ref().unwrap().is_file());
        }
        for kept in [ambiguous_claim, ambiguous_pending, foreign, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
    }

    #[test]
    fn custom_home_archives_only_its_confirmed_shared_records() {
        let profile = Fixture::new();
        let custom = Fixture::new();
        let packages = profile.home.join(PACKAGES);
        custom.expired("custom-run");
        record_package_home(&custom.home, &packages, "custom-run").unwrap();
        record_package_home(&profile.home, &packages, "foreign-run").unwrap();
        record_package_home(&profile.home, &packages, "conflicting-run").unwrap();
        record_package_home(&custom.home, &packages, "conflicting-run").unwrap();

        let claim = profile.json("packages/owned/claim.json", json!({"run":"custom-run"}));
        let pending = profile.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"custom-run"}),
        );
        let foreign = profile.json(
            "packages/foreign/applications/pending.json",
            json!({"runId":"foreign-run"}),
        );
        let unconfirmed = profile.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-run"}),
        );
        let conflicting = profile.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting-run"}),
        );
        let legacy = profile.json(
            "packages/older/claim.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect_shared = || {
            collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };

        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert!(claim.is_file() && pending.is_file());

        let journal = custom.home.join("flows/custom-run");
        fs::rename(&journal, custom.root.join("retired-journal")).unwrap();

        let contents = [&claim, &pending].map(|path| fs::read(path).unwrap());
        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 0);
        assert_eq!(report.items.len(), 2);
        for (path, contents) in [claim, pending].into_iter().zip(contents) {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(item.removed && archive.starts_with(packages.join(".removed")));
            assert_eq!(fs::read(archive).unwrap(), contents);
        }
        for kept in [foreign, unconfirmed, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
        assert!(legacy.is_file());
    }

    #[test]
    fn an_external_directory_link_is_not_followed_for_size_or_removal() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        let dir = marker.parent().unwrap();
        let outside = f.temp.join("external");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"outside the Zodchi home").unwrap();
        let link = dir.join("junction");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        create_junction(&link, &outside).expect("junction fixture unavailable");
        assert_eq!(
            fs::read(link.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 7);
        assert!(!dir.exists());
        assert_eq!(
            fs::read(outside.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
    }
}
