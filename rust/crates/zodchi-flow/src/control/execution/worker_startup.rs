use super::*;

pub(super) fn report_launch(
    journal: &Journal,
    id: &str,
    rerun: Option<&str>,
    launch: impl FnOnce(&Journal, &str, Option<&str>) -> Result<Exit>,
) -> Result<Exit> {
    let error = match launch(journal, id, rerun) {
        Err(error) if error.0 == zodchi_core::job::FLOW_WINDOWS_DETACH_REFUSED => error,
        result => return result,
    };
    let run_path = journal.file("run.json");
    let run: Value = match std::fs::read(&run_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(run) => run,
        None => return Err(error),
    };
    if run["workflow"] != "code-package" || run["runId"] != id {
        return Err(error);
    }
    let events_clean = match std::fs::metadata(journal.file("events.jsonl")) {
        Ok(meta) => {
            meta.is_file()
                && meta.len() == 0
                && std::fs::File::open(journal.file("events.jsonl")).is_ok()
        }
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    };
    let clean = rerun.is_none()
        && events_clean
        && [
            "lock",
            "worker.json",
            "worker-result.json",
            "result.json",
            "shutdown-request.json",
        ]
        .iter()
        .all(|name| matches!(journal.file(name).try_exists(), Ok(false)));
    let next = if clean {
        format!("With the same Zodchi home, open a terminal independently of this shell and run `zodchi flow code-package --resume {id} --detach`. If Windows still refuses, run `zodchi flow code-package --resume {id}` in the foreground and leave that terminal open. Do not start a new run or add --rerun.")
    } else {
        format!("Run `zodchi flow status {id} --handoff` and reconcile any recorded effects before resuming. Do not start a new run or add --rerun.")
    };
    let mut result = json!({
        "runId": id, "status": "detach_refused", "journal": run_path.parent(),
        "error": "Windows denied the detached Flow worker launch (error 5); the caller's job object may forbid breakaway. No worker was submitted by this attempt.",
        "next": next,
    });
    if clean {
        result["workerStartup"] = json!("created");
    }
    Ok(Exit { result, code: 2 })
}

pub(super) fn launch_if_inactive(
    journal: &Journal,
    id: &str,
    rerun: Option<&str>,
    detach: bool,
    launch: impl FnOnce(&Journal, &str, Option<&str>) -> Result<Exit>,
) -> Result<Option<Exit>> {
    if detach && !journal.file("result.json").is_file() && !journal.active() {
        launch(journal, id, rerun).map(Some)
    } else {
        Ok(None)
    }
}

pub(super) fn record_worker_entry(journal: &Journal, pid: u32, start: &str) -> Result<()> {
    journal
        .write_value(
            &format!("worker-started-{pid}.json"),
            &json!({ "pid": pid, "start": start }),
        )
        .map(drop)
}

pub(in crate::control) fn worker_startup(journal: &Journal) -> Option<&'static str> {
    let worker: Value =
        serde_json::from_slice(&std::fs::read(journal.file("worker.json")).ok()?).ok()?;
    let pid = u32::try_from(worker["pid"].as_u64()?)
        .ok()
        .filter(|pid| *pid > 0)?;
    let witness = std::fs::read(journal.file(&format!("worker-started-{pid}.json")))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let confirmed = witness.as_ref().is_some_and(|entry| {
        entry["pid"].as_u64() == Some(u64::from(pid))
            && entry["start"]
                .as_str()
                .filter(|start| !start.is_empty())
                .is_some_and(|start| {
                    zodchi_core::process::process_start(pid).as_deref() == Some(start)
                        && matches!(
                            zodchi_core::process::probe(pid),
                            zodchi_core::process::Probe::Alive
                        )
                })
    });
    Some(if confirmed { "running" } else { "submitted" })
}
