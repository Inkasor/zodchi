use super::*;

pub(super) fn stale(live: bool, age: Option<u64>, wait: Option<&Value>) -> bool {
    live && age.is_some_and(|seconds| seconds > STALE_SECONDS)
        && !wait.is_some_and(|wait| wait.is_object() && wait["stopReason"].is_null())
}

pub(super) fn run_ids(flows: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(flows) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound && !flows.try_exists()? => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error.into()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if journal::is_run_id(&id) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            ids.push(id);
        }
    }
    ids.sort();
    Ok(ids)
}

/// The waves that own package runs: by linked run id, and by the launch label of
/// an intent whose run was not linked yet.
pub(super) fn wave_owners(
    home: &Path,
    ids: &[String],
) -> (HashMap<String, String>, HashMap<String, String>) {
    let (mut runs, mut labels) = (HashMap::new(), HashMap::new());
    for id in ids {
        let Ok((journal, run)) = Journal::open(home, id) else {
            continue;
        };
        if run["workflow"] != "wave" {
            continue;
        }
        let Ok(events) = journal.snapshot() else {
            continue;
        };
        for event in events {
            if let Some(run) = event["runId"]
                .as_str()
                .filter(|_| event["kind"] == "wave-launch-run")
            {
                runs.insert(run.to_owned(), id.clone());
            }
            if let Some(label) = event["label"]
                .as_str()
                .filter(|_| event["kind"] == "wave-launch-intent")
            {
                labels.insert(label.to_owned(), id.clone());
            }
        }
    }
    (runs, labels)
}

pub(crate) fn package_isolated(run: &Value) -> bool {
    // Older journals may have only the top-level flag. The default is in-place.
    run["inputs"]["args"]["isolated"]
        .as_bool()
        .or_else(|| run["isolated"].as_bool())
        .unwrap_or(false)
}

pub(crate) fn repo_identity(path: &Path) -> Result<PathBuf> {
    if !path.is_dir() {
        return fail(format!(
            "Expected a Git repository directory: {}",
            path.display()
        ));
    }
    let common = Git::new(path).run(&["rev-parse", "--git-common-dir"])?;
    let common = Path::new(common.trim_end_matches(['\r', '\n']));
    if common.is_absolute() {
        return Ok(fs::canonicalize(common)?);
    }
    // Resolve relative output from Git against the physical directory, including through aliases.
    Ok(fs::canonicalize(fs::canonicalize(path)?.join(common))?)
}

pub(super) fn filter_repo(home: &Path, ids: &mut Vec<String>, repo: Option<&Path>) {
    let Some(repo) = repo else { return };
    let mut identities = HashMap::new();
    ids.retain(|id| {
        let Ok((_, run)) = Journal::open(home, id) else {
            return false;
        };
        // A wave's frozen target identifies its row. Its launch links identify ownership.
        let path = if run["workflow"] == "wave" {
            run["inputs"]["repo"]
                .as_str()
                .or_else(|| run["repo"].as_str())
        } else {
            run["repo"].as_str()
        };
        let Some(path) = path else { return false };
        let identity = identities
            .entry(path.to_owned())
            .or_insert_with(|| repo_identity(Path::new(path)).ok());
        identity.as_deref() == Some(repo)
    });
}

impl Integration {
    pub(super) fn landed(&self, run: &Value) -> bool {
        if self.landed {
            return true;
        }
        // Older land calls left only the fast-forward in Git. Use the run's pinned
        // branch and the recorded integration commit. A base/no-op proves nothing.
        let (Some(base), Some(repo), Some(branch)) = (
            self.legacy_base.as_deref(),
            run["repo"].as_str(),
            run["branch"].as_str(),
        ) else {
            return false;
        };
        self.commit != base
            && branch.starts_with("refs/heads/")
            && Git::with_preview(|| {
                Git::new(Path::new(repo))
                    .test(&["merge-base", "--is-ancestor", &self.commit, branch])
                    .is_ok_and(|ancestor| ancestor)
            })
    }
}

pub(super) fn integration_records(home: &Path) -> HashMap<String, Vec<Integration>> {
    let mut by_run: HashMap<String, Vec<Integration>> = HashMap::new();
    let Ok(dirs) = fs::read_dir(home.join("integrations")) else {
        return by_run;
    };
    for dir in dirs.flatten() {
        if !dir.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(state) = read_stored(&dir.path().join("state.json")) else {
            continue;
        };
        let (Some(reference), Some(items)) =
            (state["reference"].as_str(), state["integrated"].as_array())
        else {
            continue;
        };
        let landed = state["landed"]["count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| {
                count
                    .checked_sub(1)
                    .and_then(|index| items.get(index))
                    .is_some_and(|item| {
                        item["commit"].is_string() && item["commit"] == state["landed"]["commit"]
                    })
            });
        let landable = state["status"] == "green" && state["pending"].is_null();
        for (index, item) in items.iter().enumerate() {
            let (Some(id), Some(commit)) = (item["runId"].as_str(), item["commit"].as_str()) else {
                continue;
            };
            by_run.entry(id.to_owned()).or_default().push(Integration {
                reference: reference.to_owned(),
                commit: commit.to_owned(),
                landed: landed.is_some_and(|count| index < count),
                landable,
                legacy_base: landed
                    .is_none()
                    .then(|| state["base"].as_str().map(str::to_owned))
                    .flatten(),
            });
        }
    }
    by_run
}

pub(super) fn attention_rows(
    home: &Path,
    repo: Option<&Path>,
    short: bool,
) -> Result<Vec<AttentionRow>> {
    attention_rows_view(home, repo, short, false)
}

fn attention_rows_view(
    home: &Path,
    repo: Option<&Path>,
    short: bool,
    operator: bool,
) -> Result<Vec<AttentionRow>> {
    let flows = journal::flows_dir(home);
    let now = SystemTime::now();
    let mut rows = Vec::new();
    let mut ids = run_ids(&flows)?;
    let (wave_runs, wave_labels) = wave_owners(home, &ids);
    filter_repo(home, &mut ids, repo);
    let integrations = integration_records(home);
    for id in ids {
        let dir = flows.join(&id);
        let live = Journal::active_at(&dir);
        let Ok((journal, run)) = Journal::open(home, &id) else {
            continue;
        };
        let mut row = empty_row(&id);
        if identify(&id, &run, &mut row).is_err() {
            continue;
        }
        let Ok(data) = JournalSnapshot::read(&journal) else {
            continue;
        };
        let snapshot = data.view(&journal, live, StageView::Snapshot);
        let Ok(approved) = read_state(&id, snapshot, true, &mut row) else {
            continue;
        };
        let last = last_state_event(snapshot.records).unwrap_or(&Value::Null);
        let receipt = snapshot.worker.unwrap_or(&Value::Null);
        let modified = journal::last_write(&dir);
        let elapsed = modified.map(|time| now.duration_since(time).unwrap_or_default());
        let age = elapsed.map(|elapsed| elapsed.as_secs());
        let status = row["status"].as_str().unwrap_or("");
        let candidate = status == "finished"
            && approved
            && row["workflow"] == "code-package"
            && package_isolated(&run)
            && !snapshot
                .records
                .iter()
                .any(|event| event["kind"] == "application finished");
        // Waves own the integration and landing of their packages.
        let wave = wave_runs
            .get(&id)
            .or_else(|| {
                run["inputs"]["args"]["label"]
                    .as_str()
                    .and_then(|label| wave_labels.get(label))
            })
            .filter(|_| row["workflow"] == "code-package");
        let integration = if candidate && wave.is_none() {
            let records = integrations.get(&id).map(Vec::as_slice).unwrap_or_default();
            if records.iter().any(|record| record.landed(&run)) {
                continue;
            }
            records.iter().min_by(|a, b| a.reference.cmp(&b.reference))
        } else {
            None
        };
        let kind = match status {
            "waiting" => "waiting",
            "stopped" => "stopped",
            "interrupted" => "interrupted",
            _ if integration.is_some() => "integrated",
            _ if candidate => "candidate",
            "running" if stale(live, age, row.get("providerWait")) => "stale",
            _ => continue,
        };
        let workflow = row["workflow"].as_str().unwrap_or("");
        let resume = if workflow == "wave" {
            format!("zodchi flow wave resume {id}")
        } else if row["providerWait"]["stopReason"] == "timed_out" {
            format!("zodchi flow {workflow} --resume {id} --resume-approval <file.json>")
        } else {
            format!("zodchi flow {workflow} --resume {id}")
        };
        let close = format!("zodchi flow close {id} --reason <text>");
        let commands = match (kind, integration, wave) {
            ("waiting", _, _) => vec![
                format!("zodchi flow reply {id} --file <text>"),
                resume,
                close,
            ],
            ("stopped" | "interrupted", _, _) => vec![resume, close],
            ("integrated", Some(record), _) => vec![if record.landable {
                format!("zodchi flow land {}", record.reference)
            } else {
                format!("zodchi flow integrate --status {}", record.reference)
            }],
            ("candidate", _, Some(wave)) => vec![format!("zodchi flow wave status {wave}")],
            ("candidate", _, None) => vec![format!("zodchi flow apply {id}")],
            _ => vec![],
        };
        let cause = row["question"]
            .as_str()
            .or_else(|| last["question"].as_str())
            .or_else(|| last["what"].as_str())
            .or_else(|| last["reason"].as_str())
            .or_else(|| last["stoppedAt"].as_str())
            .or_else(|| receipt["reason"].as_str())
            .or_else(|| receipt["stoppedAt"].as_str())
            .unwrap_or(match kind {
                "interrupted" => "Worker gone; run can be resumed",
                "candidate" => "Approved candidate awaits application",
                "stale" => "Live journal has not changed for over an hour",
                "waiting" => "Waiting for owner",
                _ => "Run stopped",
            });
        let cause = match (kind, integration, wave) {
            ("integrated", Some(record), _) if record.landable => {
                format!("Integrated into {}, awaiting landing", record.reference)
            }
            ("integrated", Some(record), _) => {
                format!(
                    "Integration into {} needs attention before landing",
                    record.reference
                )
            }
            ("candidate", _, Some(wave)) => {
                format!("Approved candidate belongs to wave {wave}, which integrates it")
            }
            _ => cause.split_whitespace().collect::<Vec<_>>().join(" "),
        };
        let line = if operator {
            let mut current = stage_batch(&id, &run, repair_snapshot(snapshot), None)
                .map(|batch| batch.current)
                .unwrap_or_else(|_| {
                    let mut current = row.clone();
                    current["state"] = row["status"].clone();
                    current
                });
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
            Some(operator_projection(&current, snapshot.records))
        } else {
            short.then(|| summary_line(&id, &run, snapshot, &row))
        };
        let age_days = age.map(|seconds| seconds / SECONDS_PER_DAY);
        let old = kind == "waiting"
            && elapsed
                .is_some_and(|elapsed| elapsed > Duration::from_secs(OLD_DAYS * SECONDS_PER_DAY));
        let row = json!({
            "runId": id, "workflow": row["workflow"], "label": row["label"], "kind": kind,
            "cause": cause, "secondsSinceLastWrite": age, "commands": commands,
            "lastWriteAt": modified.and_then(utc_timestamp), "ageDays": age_days, "old": old,
        });
        rows.push(AttentionRow {
            modified,
            row,
            line,
        });
    }
    rows.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.row["runId"].as_str().cmp(&b.row["runId"].as_str()))
    });
    Ok(rows)
}

impl ListOptions {
    pub(super) fn parse(args: &[String], attention: bool) -> Result<Self> {
        let mut options = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(flag) = args.next() {
            match flag {
                "--repo" if options.repo.is_none() => options.repo = Some(repo_arg(args.next())?),
                "--short" if !options.short => options.short = true,
                "--json" if attention && !options.json => options.json = true,
                "--active" if !attention && !options.active => options.active = true,
                "--live" if !attention && !options.live => options.live = true,
                _ => return fail(USAGE),
            }
        }
        options.short &= !options.json;
        Ok(options)
    }
}

pub(super) fn repo_arg(arg: Option<&str>) -> Result<PathBuf> {
    let Some(path) = arg.filter(|arg| !arg.is_empty() && !arg.starts_with("--")) else {
        return fail("--repo needs a Git repository directory.");
    };
    repo_identity(Path::new(path))
}

pub(crate) fn attention_output(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let operator = args.iter().any(|arg| arg == "--operator");
    if operator
        && args
            .iter()
            .any(|arg| matches!(arg.as_str(), "--json" | "--short" | "--handoff"))
    {
        return fail(
            "--operator is a text view; do not combine it with --json, --short, or --handoff.",
        );
    }
    if args.iter().filter(|arg| *arg == "--operator").count() > 1 {
        return fail(USAGE);
    }
    let filtered: Vec<_> = args
        .iter()
        .filter(|arg| *arg != "--operator")
        .cloned()
        .collect();
    let options = ListOptions::parse(&filtered, true)?;
    if operator {
        let rows = attention_rows_view(
            &Config::new(None)?.home,
            options.repo.as_deref(),
            false,
            true,
        )?;
        if let Some(text) = text {
            *text = Some(
                rows.iter()
                    .filter_map(|item| item.line.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            );
        }
        return Ok(Exit {
            code: if rows.is_empty() { 0 } else { 2 },
            result: Value::Array(rows.into_iter().map(|item| item.row).collect()),
        });
    }
    let text = text.filter(|_| options.short);
    let rows = attention_rows(
        &Config::new(None)?.home,
        options.repo.as_deref(),
        text.is_some(),
    )?;
    if let Some(text) = text {
        let mut lines = Vec::new();
        for item in rows.iter().filter(|item| item.row["old"] != true) {
            render_attention(item, &mut lines);
        }
        let mut old = rows
            .iter()
            .filter(|item| item.row["old"] == true)
            .peekable();
        if old.peek().is_some() {
            lines.push("older than 7 days:".to_owned());
        }
        for item in old {
            render_attention(item, &mut lines);
        }
        *text = Some(lines.join("\n"));
    }
    Ok(Exit {
        code: if rows.is_empty() { 0 } else { 2 },
        result: Value::Array(rows.into_iter().map(|item| item.row).collect()),
    })
}

pub(super) fn render_attention(item: &AttentionRow, lines: &mut Vec<String>) {
    if let Some(line) = &item.line {
        let cause = item.row["cause"].as_str().unwrap_or_default();
        lines.push(format!("{line}  {cause}"));
        lines.extend(
            item.row["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|command| format!("  {command}")),
        );
    }
}

pub(super) fn hint(home: &Path, repo: Option<&Path>, shown: &[String]) {
    if let Ok(rows) = attention_rows(home, repo, false) {
        let count = rows
            .iter()
            .filter(|item| {
                item.row["runId"]
                    .as_str()
                    .is_some_and(|id| !shown.iter().any(|shown| shown == id))
            })
            .count();
        if count > 0 {
            eprintln!("{count} runs need attention: zodchi flow attention");
        }
    }
}

pub(crate) fn list_output(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let options = ListOptions::parse(args, false)?;
    let text = text.filter(|_| options.short);
    let home = Config::new(None)?.home;
    let flows = journal::flows_dir(&home);
    let now = SystemTime::now();
    let mut rows = Vec::new();
    let repo = options.repo.as_deref();
    let mut ids = run_ids(&flows)?;
    filter_repo(&home, &mut ids, repo);
    for id in ids {
        let dir = flows.join(&id);
        let live = Journal::active_at(&dir);
        if options.live && !live {
            continue;
        }
        let Observation { mut row, line, .. } = observe(&home, &id, live, false, text.is_some());
        if options.active
            && (matches!(row["status"].as_str(), Some("finished" | "closed"))
                || (!live && row["waiting"].is_null()))
        {
            continue;
        }
        let modified = journal::last_write(&dir);
        let timestamp = modified.and_then(utc_timestamp);
        let age = modified.map(|time| now.duration_since(time).unwrap_or_default().as_secs());
        if row["error"].is_null() {
            row["error"] = if timestamp.is_some() {
                Value::Null
            } else {
                json!("No readable journal file modification time.")
            };
        }
        row["lastWriteAt"] = json!(timestamp);
        row["secondsSinceLastWrite"] = json!(age);
        row["live"] = json!(live);
        row["stale"] = json!(stale(live, age, row.get("providerWait")));
        rows.push((modified, id, row, line));
    }
    rows.sort_by(|(a_time, a_id, ..), (b_time, b_id, ..)| {
        b_time.cmp(a_time).then_with(|| a_id.cmp(b_id))
    });
    hint(
        &home,
        repo,
        &rows
            .iter()
            .map(|(_, id, ..)| id.clone())
            .collect::<Vec<_>>(),
    );
    let (stamp, printed_at) = control::current_printed_at();
    for (_, _, row, _) in &mut rows {
        row["printedAt"] = printed_at.clone();
    }
    if let Some(text) = text {
        *text = Some(format!(
            "{}\n{}",
            stamp,
            rows.iter()
                .map(|(_, _, row, line)| {
                    line.clone().unwrap_or_else(|| {
                        let mut row = row.clone();
                        row["state"] = json!("error");
                        control::run_line(&row)
                    })
                })
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    Ok(Exit {
        code: 0,
        result: Value::Array(rows.into_iter().map(|(_, _, row, _)| row).collect()),
    })
}

pub(super) fn utc_timestamp(time: SystemTime) -> Option<String> {
    const NANOS_PER_SECOND: i128 = 1_000_000_000;
    const SECONDS_PER_DAY: i128 = 86_400;
    const DAYS_PER_CYCLE: i128 = 146_097;
    let nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    let seconds = nanos.div_euclid(NANOS_PER_SECOND);
    let days = seconds.div_euclid(SECONDS_PER_DAY);
    // Every 400 Gregorian years contain 97 leap days. Start at the cycle containing the file time.
    let mut year = 1970 + 400 * days.div_euclid(DAYS_PER_CYCLE);
    let mut day = days.rem_euclid(DAYS_PER_CYCLE);
    let leap = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let year_days = 365 + leap as i128;
        if day < year_days {
            break leap;
        }
        day -= year_days;
        year += 1;
    };
    if !(0..=9999).contains(&year) {
        return None;
    }
    let mut month = 1;
    for length in [
        31,
        28 + leap as i128,
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    let day = day + 1;
    let clock = seconds.rem_euclid(SECONDS_PER_DAY);
    let (hour, minute, second) = (clock / 3600, clock / 60 % 60, clock % 60);
    let fraction = nanos.rem_euclid(NANOS_PER_SECOND);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:09}Z"
    ))
}
