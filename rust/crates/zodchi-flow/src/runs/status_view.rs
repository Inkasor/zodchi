use super::*;

pub(super) fn observe(
    home: &Path,
    id: &str,
    live: bool,
    details: bool,
    short: bool,
) -> Observation {
    let mut row = empty_row(id);
    let mut line = None;
    let state = (|| {
        let (journal, run) = Journal::open(home, id)?;
        identify(id, &run, &mut row)?;
        let data = JournalSnapshot::read(&journal)?;
        let snapshot = data.view(&journal, live, StageView::Snapshot);
        let approved = read_state(id, snapshot, details, &mut row)?;
        if details && run["workflow"] == crate::release_sequence::NAME {
            crate::release_sequence::status(&run, snapshot.records, &mut row);
            crate::release_sequence::add_linux_attachment_to_status(&journal, &mut row);
        }
        if short {
            line = Some(summary_line(id, &run, snapshot, &row));
        }
        Ok::<_, GatewayError>(approved)
    })();
    let approved = match state {
        Ok(approved) => approved,
        Err(error) => {
            row["error"] = json!(error.0);
            false
        }
    };
    Observation {
        row,
        approved,
        line,
    }
}

pub(super) fn summary_line(
    id: &str,
    run: &Value,
    snapshot: StageSnapshot<'_>,
    row: &Value,
) -> String {
    match stage_batch(id, run, snapshot, None) {
        Ok(batch) => control::run_line(&batch.current),
        Err(_) => {
            let mut row = row.clone();
            row["state"] = row["status"].clone();
            control::run_line(&row)
        }
    }
}

pub(crate) fn short_status(id: &str, handoff: bool) -> Result<Exit> {
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    let live = journal.active();
    let data = JournalSnapshot::read(&journal)?;
    let snapshot = data.view(&journal, live, StageView::Snapshot);
    let current = stage_batch(id, &run, snapshot, None)?.current;
    Ok(Exit {
        code: 0,
        result: if handoff {
            // A reply or resume supersedes an earlier worker receipt.
            let receipt = match current["state"].as_str() {
                Some("finished") => snapshot.result,
                Some("waiting" | "stopped") => snapshot.worker,
                _ => None,
            };
            json!({ "schemaVersion": 1, "run": current,
                "handoff": control::describe_handoff(&run, snapshot.records, receipt) })
        } else {
            json!({ "schemaVersion": 1, "run": current })
        },
    })
}
