use super::*;

impl<'a> WaitOptions<'a> {
    pub(super) fn parse(args: &'a [String]) -> Result<Self> {
        let stage_mode = args.windows(2).any(|pair| pair == ["--on", "stage"]);
        let mut options = Self {
            ids: Vec::new(),
            all: false,
            repo: None,
            timeout: None,
            on_stage: false,
            json: false,
            after: None,
        };
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--all" if !options.all => options.all = true,
                "--repo" if options.repo.is_none() => options.repo = Some(repo_arg(args.next())?),
                "--on" if stage_mode && !options.on_stage => {
                    if args.next() != Some("stage") {
                        return fail(USAGE);
                    }
                    options.on_stage = true;
                }
                "--after" if stage_mode && options.after.is_none() => {
                    options.after = Some(args.next().ok_or_else(|| {
                        GatewayError("--after needs a stage cursor or start.".into())
                    })?);
                }
                "--json" if stage_mode => options.json = true,
                "--timeout-min" if options.timeout.is_none() => {
                    let Some(timeout) = args
                        .next()
                        .and_then(|value| value.parse::<f64>().ok())
                        .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
                    else {
                        return fail(format!(
                            "--timeout-min needs a finite, nonnegative duration in minutes.\n{USAGE}"
                        ));
                    };
                    options.timeout = Some(timeout);
                }
                id if journal::is_run_id(id) => options.ids.push(id),
                _ => return fail(USAGE),
            }
        }
        // --all takes no IDs. A named wait takes at least one ID.
        if options.all != options.ids.is_empty()
            || stage_mode != options.on_stage
            || (!options.all && options.repo.is_some())
        {
            return fail(USAGE);
        }
        Ok(options)
    }
}

pub(crate) fn wait(args: &[String], mut text: Option<&mut Option<String>>) -> Result<Exit> {
    let options = WaitOptions::parse(args)?;
    let started = Instant::now();
    if options.on_stage {
        return wait_stages(options, started, text);
    }
    let home = Config::new(None)?.home;
    let flows = journal::flows_dir(&home);
    let repo = options.repo.as_deref();
    let ids = if options.all {
        let mut ids = run_ids(&flows)?;
        filter_repo(&home, &mut ids, repo);
        ids.retain(|id| Journal::active_at(&flows.join(id)));
        if ids.is_empty() {
            hint(&home, repo, &[]);
            return fail("No live runs to wait for.");
        }
        ids
    } else {
        for id in &options.ids {
            let dir = flows.join(id);
            if !dir.is_dir() || matches!(dir.join("run.json").try_exists(), Ok(false)) {
                return fail(format!("No run {id} in {}.", flows.display()));
            }
        }
        options.ids.into_iter().map(str::to_owned).collect()
    };

    loop {
        let mut rows = Vec::with_capacity(ids.len());
        let mut lines = Vec::with_capacity(ids.len());
        for id in &ids {
            let live = Journal::active_at(&flows.join(id));
            let Observation {
                mut row,
                approved,
                line,
            } = observe(&home, id, live, true, true);
            if row["status"] != "running" {
                hint(&home, repo, std::slice::from_ref(id));
                let (stamp, printed_at) = control::current_printed_at();
                row["printedAt"] = printed_at;
                if let Some(text) = text.as_deref_mut() {
                    *text = Some(format!(
                        "{stamp}\n{}",
                        line.unwrap_or_else(|| control::run_line(&row))
                    ));
                }
                return Ok(Exit {
                    code: if approved { 0 } else { 2 },
                    result: row,
                });
            }
            lines.push(line.unwrap_or_else(|| control::run_line(&row)));
            rows.push(row);
        }
        let sleep = if let Some(timeout) = options.timeout {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                hint(&home, repo, &ids);
                let (stamp, printed_at) = control::current_printed_at();
                for row in &mut rows {
                    row["printedAt"] = printed_at.clone();
                }
                if let Some(text) = text.as_deref_mut() {
                    *text = Some(format!("{stamp}\n{}", lines.join("\n")));
                }
                return Ok(Exit {
                    code: 3,
                    result: json!({ "status": "timeout", "runs": rows }),
                });
            }
            remaining.min(POLL_INTERVAL)
        } else {
            POLL_INTERVAL
        };
        thread::sleep(sleep);
    }
}

pub(super) fn wait_stages(
    options: WaitOptions<'_>,
    started: Instant,
    text: Option<&mut Option<String>>,
) -> Result<Exit> {
    let (view, text) = match (options.json, text) {
        (true, _) => (StageView::Events, None),
        (false, Some(text)) => (StageView::Text, Some(text)),
        (false, None) => (StageView::DetailedEvents, None),
    };
    let replay = options.after == Some("start");
    let mut positions = match options.after {
        Some(cursor) if !replay => decode_stage_cursor(cursor)?,
        _ => StageCursor::new(),
    };
    let home = std::env::var_os("ZODCHI_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".zodchi"));
    let flows = journal::flows_dir(&home);
    let mut ids = if options.all {
        let mut live = run_ids(&flows)?;
        live.retain(|id| Journal::active_at(&flows.join(id)));
        live.extend(positions.keys().cloned());
        live
    } else {
        options.ids.iter().map(|id| (*id).to_owned()).collect()
    };
    ids.sort();
    ids.dedup();
    filter_repo(&home, &mut ids, options.repo.as_deref());
    if ids.is_empty() {
        return fail("No live runs to wait for.");
    }
    positions.retain(|id, _| ids.binary_search(id).is_ok());

    loop {
        let mut events = Vec::new();
        let mut lines = Vec::new();
        let mut all_finished = true;
        let mut needs_attention = false;
        for id in &ids {
            let position = positions.get(id).copied();
            if position.is_some_and(|position| position.finished) {
                continue;
            }
            let (journal, run) = Journal::open(&home, id)?;
            // Sample worker state before its receipt and the journal, as status does.
            let live = journal.active();
            let data = JournalSnapshot::read(&journal)?;
            let snapshot = data.view(&journal, live, view);
            let after = position.or_else(|| replay.then(StagePosition::default));
            let batch = stage_batch(id, &run, snapshot, after)?;
            positions.insert(id.clone(), batch.position);
            all_finished &= batch.position.finished;
            needs_attention |= batch.needs_attention;
            events.extend(batch.events);
            lines.extend(batch.text);
        }
        if !events.is_empty() || !lines.is_empty() {
            let cursor = encode_stage_cursor(&positions);
            if let Some(text) = text {
                lines.push(format!("cursor: {cursor}"));
                *text = Some(lines.join("\n"));
            }
            return Ok(Exit {
                code: if needs_attention { 2 } else { 0 },
                result: json!({ "schemaVersion": 1, "status": "changed", "events": events, "cursor": cursor }),
            });
        }
        if all_finished {
            return fail(
                "All selected runs have finished and their finishes were already delivered.",
            );
        }
        let sleep = if let Some(timeout) = options.timeout {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                let cursor = encode_stage_cursor(&positions);
                if let Some(text) = text {
                    *text = Some(format!("timeout\ncursor: {cursor}"));
                }
                return Ok(Exit {
                    code: 3,
                    result: json!({ "schemaVersion": 1, "status": "timeout", "events": [], "cursor": cursor }),
                });
            }
            remaining.min(POLL_INTERVAL)
        } else {
            POLL_INTERVAL
        };
        thread::sleep(sleep);
    }
}
