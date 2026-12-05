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
            crate::release_sequence::status_with_journal(
                &journal,
                &run,
                snapshot.records,
                &mut row,
            );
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
    let projected = repair_snapshot(snapshot);
    match stage_batch(id, run, projected, None) {
        Ok(batch) => {
            let mut current = batch.current;
            if !snapshot.live
                && !snapshot
                    .result
                    .is_some_and(|result| finished_event(snapshot.records, Some(result)).is_some())
            {
                project_repair_readiness(
                    &mut current,
                    RepairStatusSurface::Short,
                    repair_readiness(snapshot.records, last_state_event(snapshot.records)),
                );
            }
            control::run_line(&current)
        }
        Err(_) => {
            let mut row = row.clone();
            row["state"] = row["status"].clone();
            control::run_line(&row)
        }
    }
}

pub(crate) fn short_status(id: &str, handoff: bool) -> Result<Exit> {
    short_status_at(&Config::new(None)?.home, id, handoff)
}

pub(super) fn short_status_at(home: &Path, id: &str, handoff: bool) -> Result<Exit> {
    let (journal, run) = Journal::open(home, id)?;
    let live = journal.active();
    let data = JournalSnapshot::read(&journal)?;
    let snapshot = data.view(&journal, live, StageView::Snapshot);
    let mut current = stage_batch(id, &run, repair_snapshot(snapshot), None)?.current;
    current["printedAt"] = control::current_printed_at().1;
    if !snapshot.live
        && !snapshot
            .result
            .is_some_and(|result| finished_event(snapshot.records, Some(result)).is_some())
    {
        project_repair_readiness(
            &mut current,
            RepairStatusSurface::Short,
            repair_readiness(snapshot.records, last_state_event(snapshot.records)),
        );
    }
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

pub(super) fn operator_projection(row: &Value, records: &[Value]) -> String {
    let unknown = journal::unknown_model_step(records);
    let event = if let Some(step) = unknown {
        let mut settled = std::collections::HashSet::new();
        records.iter().rev().find(|event| {
            let Some(attempt) = event["attempt"].as_u64() else {
                return false;
            };
            if event["step"] != step {
                return false;
            }
            if matches!(event["kind"].as_str(), Some("done" | "safety blocked"))
                || (event["kind"] == "stop"
                    && event["stoppedAt"].as_str().is_some_and(|at| {
                        (at.starts_with("gateway ") && !at.starts_with("gateway unknown"))
                            || at.starts_with("invalid answer at ")
                    }))
            {
                settled.insert(attempt);
                return false;
            }
            !settled.contains(&attempt)
                && (event["kind"] == "submitted"
                    || (event["kind"] == "intent"
                        && (event["model"].is_string()
                            || matches!(
                                event["effect"].as_str(),
                                Some("gateway job" | "acceptor" | "expert job")
                            ))))
        })
    } else {
        current_status_event(records).filter(|event| {
            matches!(
                (row["state"].as_str(), event["kind"].as_str()),
                (Some("waiting"), Some("waiting")) | (Some("stopped"), Some("stop"))
            ) && (row["step"].is_null() || row["step"] == event["step"])
        })
    };
    control::render_operator_view(
        control::OperatorView {
            row,
            event,
            resume: if unknown.is_some() {
                control::OperatorResume::UnknownPaidEffect
            } else if row["workflow"] == "code-package"
                && row["state"] == "stopped"
                && row["stop"]["failureKind"] == "preflight"
                && row["stop"]["commandStarted"] == false
                && event.is_some_and(|event| {
                    event["kind"] == "stop"
                        && event["stoppedAt"].as_str().is_some_and(|at| {
                            event["step"]
                                .as_str()
                                .is_some_and(|step| at == format!("infrastructure at {step}"))
                        })
                })
            {
                // Preflight runs before the verification batch starts. The package
                // resume policy retries an infrastructure stop without a manual rerun.
                control::OperatorResume::RetryAllowed
            } else {
                control::OperatorResume::NotProved
            },
        },
        control::system_offset_at,
    )
}

pub(crate) fn operator_status(id: &str) -> Result<(Exit, String)> {
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    let live = journal.active();
    let data = JournalSnapshot::read(&journal)?;
    let snapshot = data.view(&journal, live, StageView::Snapshot);
    let mut current = stage_batch(id, &run, repair_snapshot(snapshot), None)?.current;
    if !snapshot.live
        && !snapshot
            .result
            .is_some_and(|result| finished_event(snapshot.records, Some(result)).is_some())
    {
        project_repair_readiness(
            &mut current,
            RepairStatusSurface::Short,
            repair_readiness(snapshot.records, last_state_event(snapshot.records)),
        );
    }
    let mut text = operator_projection(&current, snapshot.records);
    if let Some(leftovers) = zodchi_flow_engine::journal::latest_temp_leftovers(snapshot.records) {
        let mut notes: Vec<_> = leftovers["prefixes"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, count)| format!("{name} {count}"))
            .collect();
        if leftovers["deletionError"].is_string() {
            notes.push("deletion failed".into());
        }
        text.push_str(&format!("Temp leftovers: {}\n", notes.join(", ")));
        current["tempLeftovers"] = leftovers;
    }
    Ok((
        Exit {
            code: 0,
            result: json!({ "schemaVersion": 1, "run": current }),
        },
        text,
    ))
}
