use super::*;

#[cfg(target_os = "linux")]
pub(super) fn process_executable(pid: u32) -> Option<PathBuf> {
    fs::read_link(Path::new("/proc").join(pid.to_string()).join("exe")).ok()
}

#[cfg(all(not(windows), not(target_os = "linux")))]
pub(super) fn process_executable(pid: u32) -> Option<PathBuf> {
    let output = std::process::Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[cfg(windows)]
pub(super) fn process_executable(pid: u32) -> Option<PathBuf> {
    use std::{
        ffi::{c_void, OsString},
        os::windows::ffi::OsStringExt,
    };
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(
            handle: Handle,
            flags: u32,
            path: *mut u16,
            len: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    let handle = unsafe { OpenProcess(0x1000, 0, pid) }; // PROCESS_QUERY_LIMITED_INFORMATION
    if handle.is_null() {
        return None;
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let success =
        unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) } != 0;
    unsafe { CloseHandle(handle) };
    success.then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
}

pub(super) fn workers(dir: &Path, ignore_pid: Option<u32>, inspect_build: bool) -> Result<Workers> {
    let mut workers = Workers::default();
    let lock = checked(&dir.join("lock"))?;
    let mut pids = BTreeSet::new();
    for name in ["lock/owner.json", "worker.json"] {
        if let Some(owner) = read_json(&dir.join(name))? {
            if journal::owner_pid(&owner).is_none() {
                // An unrecognizable receipt cannot establish that its worker is gone.
                workers.active = true;
                workers.unknown_build = true;
            }
            let Some(pid) = journal::live_pid(&owner) else {
                continue;
            };
            if ignore_pid == Some(pid) {
                continue;
            }
            workers.active = true;
            if inspect_build && pids.insert(pid) {
                let executable = owner["executable"]
                    .as_str()
                    .or_else(|| owner["exe"].as_str())
                    .map(PathBuf::from)
                    .or_else(|| process_executable(pid));
                match executable.filter(|path| path.is_absolute()) {
                    Some(path) => workers.builds.extend(build_on_path(&path)),
                    None => workers.unknown_build = true,
                }
            }
        } else if name == "lock/owner.json"
            && lock.as_ref().is_some_and(|m| {
                m.modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_none_or(|age| age.as_secs() < 60)
            })
        {
            workers.active = true;
            workers.unknown_build = true;
        }
    }
    Ok(workers)
}

pub(super) fn run_state(
    journal: &Journal,
    run: &Value,
    ignore_pid: Option<u32>,
    inspect_build: bool,
) -> Result<Run> {
    let event_path = journal.file("events.jsonl");
    require_file(&event_path)?;
    let events = journal.snapshot()?;
    let result = read_json(&journal.file("result.json"))?;
    let end = journal::finished_event(&events, result.as_ref());
    let result = result.as_ref().unwrap_or(&Value::Null);
    let verdict = end.and_then(|event| event["verdict"].as_str());
    let approved = if result["approved"] == true
        || result["verdict"] == "approved"
        || verdict == Some("approved")
    {
        Some(true)
    } else {
        result["approved"]
            .as_bool()
            .or_else(|| verdict.map(|_| false))
    };
    let applied = journal::candidate_applied(&events).is_some_and(|r| r["status"] == "applied");
    let awaiting_application = !applied
        && (result["application"]["status"] == "pending"
            || (approved == Some(true)
                && (run["isolated"] == true || run["inputs"]["args"]["isolated"] == true)));
    let mut dependencies = BTreeSet::new();
    for key in ["previousReview", "verificationRun"] {
        dependencies.extend(
            run[key]
                .as_str()
                .filter(|id| journal::is_run_id(id))
                .map(id_key),
        );
    }
    for event in &events {
        let dependency = match event["kind"].as_str() {
            Some("child intent") => event["runId"].as_str(),
            Some("ops-repair") => event["child"].as_str(),
            _ => None,
        };
        dependencies.extend(dependency.filter(|id| journal::is_run_id(id)).map(id_key));
    }
    Ok(Run {
        finished: end.is_some(),
        unobserved_gateway: has_unobserved_flow_responses(&events),
        finished_at: end.and_then(|event| parse_iso_ms(event["at"].as_str()?)),
        approved,
        applied,
        awaiting_application,
        workers: workers(&journal.dir, ignore_pid, inspect_build)?,
        pin: run["buildCommit"].as_str().map(String::from),
        sources: journal::source_ids(run).map(id_key).collect(),
        dependencies,
        writer_blocked_tools: run["verificationPlan"].get("writerBlockedTools").cloned(),
    })
}

pub(super) fn open_run(home: &Path, id: &str) -> Result<(Journal, Value)> {
    require_file(&journal::flows_dir(home).join(id).join("run.json"))?;
    Journal::open(home, id)
}

pub(super) fn id_key(id: &str) -> String {
    if cfg!(windows) {
        id.trim_end_matches('.').to_ascii_lowercase()
    } else {
        id.to_owned()
    }
}

impl Runs {
    pub(super) fn load(home: &Path, inspect_build: bool) -> Result<Self> {
        let mut runs = Self::default();
        for entry in entries(&journal::flows_dir(home))? {
            if is_retired_journal(&entry) {
                match ordinary_dir(&entry) {
                    Ok(true) => runs.retired.push(entry),
                    Ok(false) => {}
                    Err(error) => runs
                        .errors
                        .push(format!("Cannot inspect {}: {error}", entry.display())),
                }
                continue;
            }
            let Some(id) = name(&entry).filter(|id| journal::is_run_id(id)) else {
                continue;
            };
            if fs::symlink_metadata(&entry).is_ok_and(|m| !linked(&m) && !m.is_dir()) {
                continue;
            }
            let run = match open_run(home, id)
                .and_then(|(journal, run)| run_state(&journal, &run, None, inspect_build))
            {
                Ok(run) => {
                    if !run.finished || run.workers.active {
                        runs.sources.extend(run.sources.iter().cloned());
                        runs.dependencies.extend(run.dependencies.iter().cloned());
                    }
                    Some(run)
                }
                Err(e) => {
                    runs.errors.push(e.0);
                    None
                }
            };
            runs.by_id.insert(id_key(id), (id.to_owned(), run));
        }
        Ok(runs)
    }

    pub(super) fn get(&self, id: &str) -> Option<&Run> {
        self.by_id.get(&id_key(id))?.1.as_ref()
    }
}

pub(super) fn run_decision(
    kind: Kind,
    id: &str,
    run: Option<&Run>,
    runs: &Runs,
    packages: &Packages,
    cutoff: i128,
    journals: bool,
) -> Decision {
    use Decision::{Keep, Remove};
    let Some(run) = run else {
        return Keep("run journal unavailable");
    };
    if run.workers.active {
        return Keep(LIVE);
    }
    if run.unobserved_gateway {
        return Keep("local gateway outcome has not been recorded");
    }
    if !run.finished {
        return Keep("run has not finished");
    }
    if matches!(
        kind,
        Kind::Writer | Kind::JournalTemp | Kind::CheckTemp | Kind::WriterGuard
    ) {
        return Remove("run finished");
    }
    if kind == Kind::Journal && !journals {
        return Keep("journal removal requires --journals");
    }
    let id = id_key(id);
    if runs.sources.contains(&id) {
        return Keep("sourceRun of an unfinished run");
    }
    if !runs.errors.is_empty() {
        return Keep("some run references could not be checked");
    }
    let expired = run.finished_at.is_some_and(|at| at < cutoff);
    if kind == Kind::Candidate {
        return if run.applied {
            Remove("candidate applied")
        } else if run.approved != Some(false) {
            Keep("candidate approval is pending application or could not be checked")
        } else if expired {
            Remove("unapproved candidate past retention")
        } else {
            Keep("unapproved candidate within retention")
        };
    }
    if packages.references.contains(&id) {
        Keep("referenced by a file under packages")
    } else if !packages.errors.is_empty() {
        Keep("some package references could not be checked")
    } else if runs.dependencies.contains(&id) {
        Keep("journal is needed by an unfinished workflow")
    } else if run.awaiting_application {
        Keep("approved candidate is awaiting application")
    } else if expired {
        Remove("unreferenced finished journal past retention")
    } else {
        Keep("journal within retention or finish time unavailable")
    }
}

pub(super) fn is_retired_journal(path: &Path) -> bool {
    name(path).is_some_and(|name| name.starts_with(".cleanup-"))
}

pub(super) fn retired_journal(path: &Path) -> Result<RetiredJournal> {
    // New retirement directories retain the original journal ID even after partial deletion.
    if let Some((_, id)) = name(path).and_then(|name| name.split_once("--")) {
        if journal::is_run_id(id) {
            return Ok(RetiredJournal::Identified(id_key(id)));
        }
    }
    for file in ["journal/run.json", "journal/result.json"] {
        let Some(record) = read_json(&path.join(file))? else {
            continue;
        };
        if let Some(id) = record["runId"].as_str().filter(|id| journal::is_run_id(id)) {
            return Ok(RetiredJournal::Identified(id_key(id)));
        }
    }
    // An interrupted legacy retirement can lose its identity before the rest of its files are deleted.
    Ok(if entries(path)?.is_empty() {
        RetiredJournal::Empty
    } else {
        RetiredJournal::Unidentified
    })
}

pub(super) fn retired_journal_exists(home: &Path, id: &str) -> Result<bool> {
    let id = id_key(id);
    for path in entries(&journal::flows_dir(home))? {
        if is_retired_journal(&path) && ordinary_dir(&path)? {
            match retired_journal(&path)? {
                RetiredJournal::Identified(retired_id) if retired_id == id => return Ok(true),
                RetiredJournal::Unidentified => return Ok(true),
                _ => {}
            }
        }
    }
    Ok(false)
}

pub(super) fn retired_decision(path: &Path, packages: &Packages) -> Result<Decision> {
    match retired_journal(path)? {
        RetiredJournal::Identified(id) if packages.references.contains(&id) => {
            return Ok(Decision::Keep(
                "retired journal is referenced by a package record",
            ));
        }
        RetiredJournal::Unidentified => {
            let flows = path.parent().expect("retirement within flows");
            for id in packages
                .references
                .iter()
                .filter(|id| journal::is_run_id(id))
            {
                if !checked(&flows.join(id).join("run.json"))?.is_some_and(|meta| meta.is_file()) {
                    return Ok(Decision::Keep(
                        "retired journal may belong to an unresolved package record",
                    ));
                }
            }
        }
        _ => {}
    }
    if !packages.errors.is_empty() {
        return Ok(Decision::Keep(
            "some package references could not be checked",
        ));
    }
    Ok(Decision::Remove("journal already retired by cleanup"))
}

pub(super) fn remove_retired_journal(
    home: &Path,
    profile_packages: Option<&Path>,
    path: &Path,
) -> Result<()> {
    let _sources_lock = lock_sources(home, false)?;
    let packages = Packages::scan(home, profile_packages, true, false);
    match retired_decision(path, &packages)? {
        Decision::Keep(reason) => fail(reason),
        Decision::Remove(_) => remove_tree(path),
    }
}

pub(super) fn remove_run_item(
    home: &Path,
    profile_packages: Option<&Path>,
    item: &Item,
    cutoff: i128,
    journals: bool,
    guard_bytes_freed: &mut Option<u64>,
) -> Result<()> {
    let id = item.run.as_deref().expect("run-owned item");
    let (mut journal, record) = open_run(home, id)?;
    if workers(&journal.dir, None, false)?.active {
        return fail(LIVE);
    }
    let sources_lock = if matches!(item.kind, Kind::Candidate | Kind::Journal) {
        Some(lock_sources(home, false)?)
    } else {
        None
    };
    let mut lock = journal.lock()?;
    let run = run_state(&journal, &record, Some(std::process::id()), false)?;
    let runs = if sources_lock.is_some() {
        Runs::load(home, false)?
    } else {
        Runs::default()
    };
    let packages = if item.kind == Kind::Journal {
        Packages::scan(home, profile_packages, true, false)
    } else {
        Packages::default()
    };
    if let Decision::Keep(reason) = run_decision(
        item.kind,
        id,
        Some(&run),
        &runs,
        &packages,
        cutoff,
        journals,
    ) {
        return fail(reason);
    }
    if run.finished && matches!(item.kind, Kind::Writer | Kind::Journal) {
        journal.load_for_shutdown()?;
        crate::gateway::finish_writer_threads(&mut journal);
    }
    if item.kind == Kind::WriterGuard {
        return remove_writer_guard(item, &journal, &run, guard_bytes_freed);
    }
    if item.kind != Kind::Journal {
        return remove_tree(&item.path);
    }
    if checked(&journal.file(writer_guard::BIN))?.is_some() {
        return fail(SCRATCH_INCOMPLETE);
    }
    let retired = retire_journal(home, id, &mut lock)?;
    crate::boundary::cut("journal retired");
    drop(lock);
    remove_tree(&retired)
        .map_err(|e| GatewayError(format!("Retired journal at {}: {}", retired.display(), e.0)))
}

pub(super) fn remove_writer_guard(
    item: &Item,
    journal: &Journal,
    run: &Run,
    guard_bytes_freed: &mut Option<u64>,
) -> Result<()> {
    let path = journal.file(writer_guard::BIN);
    if item.path != path {
        return fail("writer stand-ins are outside the run's guard directory");
    }
    let Some(scratch) = writer_guard::Scratch::scan(&path, run.writer_blocked_tools.as_ref())?
    else {
        return fail("writer stand-in directory no longer exists");
    };
    scratch.remove(guard_bytes_freed.insert(0))
}

pub(super) fn retire_journal(
    home: &Path,
    id: &str,
    lock: &mut journal::RunLock,
) -> Result<PathBuf> {
    let retired =
        journal::flows_dir(home).join(format!(".cleanup-{}--{id}", journal::new_run_id()));
    fs::create_dir(&retired)?;
    let destination = retired.join("journal");
    if let Err(error) = lock.move_journal(&destination) {
        let _ = fs::remove_dir(&retired);
        return Err(error);
    }
    Ok(retired)
}
