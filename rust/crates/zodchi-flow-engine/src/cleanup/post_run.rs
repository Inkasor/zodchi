use super::*;

/// The workflow call has released its lock and any processes it used. Cleanup has its own receipt.
pub fn after_run(exit: Exit) -> Exit {
    if exit.result["status"] != "submitted" && exit.result.get("claimLeftOpen").is_none() {
        if let Some(id) = exit.result["runId"].as_str() {
            clean_after_run(id);
        }
    }
    exit
}

/// This is best effort and must never replace the workflow's result or exit code.
pub(super) fn clean_after_run(id: &str) {
    let result = zodchi_home().and_then(|home| clean_finished(&home, &std::env::temp_dir(), id));
    if let Err(error) = result {
        eprintln!("Flow cleanup for {id}: {error}");
    }
}

pub(super) fn clean_finished(home: &Path, temp: &Path, id: &str) -> Result<()> {
    // Some workflows refuse before creating a journal.
    if !journal::is_run_id(id)
        || checked(&journal::flows_dir(home).join(id).join("run.json"))?.is_none()
    {
        return Ok(());
    }
    let (mut journal, record) = open_run(home, id)?;
    require_file(&journal.file("events.jsonl"))?;
    if !journal
        .snapshot()?
        .iter()
        .any(|event| event["kind"] == "finished")
    {
        return Ok(());
    }
    if read_json(&journal.file("lock/owner.json"))?
        .is_some_and(|owner| journal::owner_pid(&owner).is_none())
    {
        return fail("The run lock has an unreadable owner.");
    }
    let _lock = journal.lock()?;
    journal.load()?;
    let mut report = Report::default();
    // A detached worker owns its worker receipt until it exits. Its workflow has already returned.
    let me = Some(std::process::id());
    if let Some(run) = report.scanned(run_state(&journal, &record, me, false).map(Some)) {
        if !run.finished || run.workers.active || run.unobserved_gateway {
            return Ok(());
        }
        crate::gateway::finish_writer_threads(&mut journal);
        clean_scratch(home, temp, id, &journal, &run, &mut report);
    }
    if !report.items.is_empty() || !report.errors.is_empty() {
        let mut event = report.json(true);
        event["kind"] = json!("cleanup");
        journal.append(event)?;
    }
    Ok(())
}

pub(super) fn clean_scratch(
    home: &Path,
    temp: &Path,
    id: &str,
    journal: &Journal,
    run: &Run,
    report: &mut Report,
) {
    let decision = Decision::Remove("run finished");
    report.record(
        home.join(WRITERS).join(id),
        Kind::Writer,
        Some(id),
        decision,
    );
    report.record(journal.file("tmp"), Kind::JournalTemp, Some(id), decision);
    report.record_writer_guard(&journal.dir, id, run, decision);
    match entries(&journal::flows_dir(home)).and_then(|dirs| {
        let ids: BTreeSet<_> = dirs
            .iter()
            .filter_map(|path| name(path))
            .map(id_key)
            .collect();
        check_temps(temp, |id| ids.contains(&id_key(id)))
    }) {
        Ok(temps) => {
            for (owner, path) in temps {
                if id_key(&owner) == id_key(id) {
                    report.record(path, Kind::CheckTemp, Some(id), decision);
                }
            }
        }
        Err(e) => report.errors.push(e.0),
    }
    for index in 0..report.items.len() {
        let item = &report.items[index];
        let mut guard_bytes_freed = None;
        let result = if item.kind == Kind::WriterGuard {
            remove_writer_guard(item, journal, run, &mut guard_bytes_freed)
        } else {
            remove_tree(&item.path)
        };
        report.record_removal(index, result, guard_bytes_freed);
    }
}
