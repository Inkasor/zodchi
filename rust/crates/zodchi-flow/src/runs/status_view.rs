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
        attach_accounting(&mut row, snapshot.records);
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
    attach_accounting(&mut current, snapshot.records);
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
    operator_status_at(&Config::new(None)?.home, id)
}

fn operator_status_at(home: &Path, id: &str) -> Result<(Exit, String)> {
    let (journal, run) = Journal::open(home, id)?;
    let live = journal.active();
    let data = JournalSnapshot::read(&journal)?;
    let snapshot = data.view(&journal, live, StageView::Snapshot);
    let mut current = stage_batch(id, &run, repair_snapshot(snapshot), None)?.current;
    attach_accounting(&mut current, snapshot.records);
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
    if let Some(line) = accounting_line(&current) {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&line);
        text.push('\n');
    }
    let withheld = snapshot
        .records
        .iter()
        .filter(|event| event["kind"] == "privacy" && event["action"] == "base line withheld")
        .count();
    if withheld > 0 {
        text.push_str(&format!(
            "privacy: {withheld} base lines withheld from review\n"
        ));
        current["privacyBaseLinesWithheld"] = json!(withheld);
    }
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

pub(crate) fn attach_accounting(row: &mut Value, records: &[Value]) {
    if let Some(accounting) = records
        .iter()
        .rev()
        .find(|event| event["kind"] == "accounting" && event["action"] == "round")
    {
        let mut value = accounting.clone();
        let limit = std::env::var("ZODCHI_ROUND_WRITE_WARN_MB")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(500);
        value["warning"] = json!(exceeds_write_warning(&accounting["writeBytes"], limit));
        value["warningThresholdMb"] = json!(limit);
        row["accounting"] = value;
    }
}

fn exceeds_write_warning(bytes: &Value, limit: u64) -> bool {
    bytes
        .as_u64()
        .is_some_and(|n| n > limit.saturating_mul(1024 * 1024))
}

fn human_bytes(bytes: u64) -> String {
    let mut amount = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB"] {
        if amount < 1024.0 {
            break;
        }
        amount /= 1024.0;
        unit = next;
    }
    format!("{amount:.1} {unit}")
}

pub(crate) fn accounting_line(row: &Value) -> Option<String> {
    let a = row.get("accounting")?;
    let cpu = a["cpuMs"]
        .as_u64()
        .map(|n| format!("{:.2} s", n as f64 / 1000.0))
        .unwrap_or_else(|| "unavailable".into());
    let written = a["writeBytes"]
        .as_u64()
        .map(human_bytes)
        .unwrap_or_else(|| "unavailable".into());
    let largest = a["largest"]["command"]
        .as_str()
        .unwrap_or("unavailable")
        .replace(['\r', '\n'], " ");
    let warning = if a["warning"] == true {
        " (write warning)"
    } else {
        ""
    };
    Some(format!(
        "Round accounting: CPU {cpu}, written {written}, largest writer {largest}{warning}"
    ))
}

#[cfg(test)]
mod accounting_tests {
    use super::*;

    #[test]
    fn default_status_dispatch_renders_terminal_and_json() {
        use zodchi_flow_code_package::status_fixtures::{StatusFixture, ID};
        const CHILD: &str = "ZODCHI_ACCOUNTING_STATUS_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let args = vec!["status".to_owned(), ID.to_owned()];
            let mut text = None;
            let exit = crate::dispatch(&args, Some(&mut text), true).unwrap();
            let rendered = text.unwrap();
            let lines: Vec<_> = rendered
                .lines()
                .filter(|line| line.starts_with("Round accounting:"))
                .collect();
            assert_eq!(lines.len(), 1);
            assert!(lines[0].contains("2.50 s"));
            assert!(lines[0].contains("2.0 MiB"));
            assert!(lines[0].contains("cargo check"));
            let mut json_args = args.clone();
            json_args.push("--json".into());
            let mut json_text = None;
            let json_exit = crate::dispatch(&json_args, Some(&mut json_text), true).unwrap();
            assert!(json_text.is_none());
            assert_eq!(exit.result["accounting"], json_exit.result["accounting"]);
            let mut redirected = None;
            let plain = crate::dispatch(&args, Some(&mut redirected), false).unwrap();
            assert!(redirected.is_none());
            assert_eq!(plain.result["accounting"], json_exit.result["accounting"]);
            return;
        }
        let mut fixture = StatusFixture::fix();
        fixture
            .journal
            .append(
                json!({"kind":"accounting", "action":"round", "step":"verify", "attempt":1,
            "cpuMs":2500, "writeBytes":2097152,
            "largest":{"commandIndex":1, "command":"cargo check", "writeBytes":2097152}}),
            )
            .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runs::status_view::accounting_tests::default_status_dispatch_renders_terminal_and_json", "--nocapture"])
            .env(CHILD, "1")
            .env("ZODCHI_HOME", &fixture.home)
            .status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn formatter_largest_writer_triggers_default_warning() {
        let bytes = json!(600u64 * 1024 * 1024 + 1);
        assert!(exceeds_write_warning(&bytes, 500));
        let row = json!({"accounting": {"cpuMs": 5, "writeBytes": bytes,
            "largest": {"command": "format", "writeBytes": 600u64 * 1024 * 1024},
            "warning": exceeds_write_warning(&bytes, 500)}});
        let line = accounting_line(&row).unwrap();
        assert!(line.contains("format"));
        assert!(line.contains("write warning"));
    }

    #[test]
    fn status_exposes_the_same_round_in_text_and_json() {
        let records = vec![
            json!({"kind":"accounting", "action":"round", "step":"verify", "attempt":1,
            "cpuMs":2500, "writeBytes":2097152,
            "largest":{"commandIndex":1, "command":"cargo check", "writeBytes":2097152}}),
        ];
        let mut row = json!({});
        attach_accounting(&mut row, &records);
        let line = accounting_line(&row).unwrap();
        assert_eq!(line.lines().count(), 1);
        assert!(line.contains("2.50 s"));
        assert!(line.contains("2.0 MiB"));
        assert!(line.contains("cargo check"));
        assert_eq!(row["accounting"]["cpuMs"], 2500);
        assert_eq!(row["accounting"]["writeBytes"], 2097152);
        assert_eq!(row["accounting"]["largest"]["command"], "cargo check");
    }

    #[test]
    fn short_status_journal_accounting_reaches_text_and_json() {
        use zodchi_flow_code_package::status_fixtures::{StatusFixture, ID};
        let mut fixture = StatusFixture::fix();
        fixture
            .journal
            .append(
                json!({"kind":"accounting", "action":"round", "step":"verify", "attempt":1,
            "cpuMs":2500, "writeBytes":2097152,
            "largest":{"commandIndex":1, "command":"cargo check", "writeBytes":2097152}}),
            )
            .unwrap();
        let exit = short_status_at(&fixture.home, ID, false).unwrap();
        let row = &exit.result["run"];
        assert_eq!(row["accounting"]["cpuMs"], 2500);
        assert_eq!(row["accounting"]["writeBytes"], 2097152);
        assert_eq!(row["accounting"]["largest"]["command"], "cargo check");
        let text = control::render_run(row);
        let lines: Vec<_> = text
            .lines()
            .filter(|line| line.starts_with("Round accounting:"))
            .collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("2.50 s"));
        assert!(lines[0].contains("2.0 MiB"));
        assert!(lines[0].contains("cargo check"));
        let (operator, operator_text) = operator_status_at(&fixture.home, ID).unwrap();
        assert_eq!(operator.result["run"]["accounting"]["writeBytes"], 2097152);
        assert_eq!(
            operator_text
                .lines()
                .filter(|line| line.starts_with("Round accounting:"))
                .count(),
            1
        );
    }
}
