use super::*;

impl Options {
    pub(super) fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self::default();
        let mut days_set = false;
        let mut hours_set = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--apply" if !options.apply => options.apply = true,
                "--journals" if !options.journals => options.journals = true,
                "--claims" if !options.claims => options.claims = true,
                "--retention-days" if !days_set => {
                    options.retention_days = args
                        .next()
                        .and_then(|n| n.parse().ok())
                        .filter(|n| (1..=365).contains(n))
                        .ok_or_else(|| {
                            GatewayError("--retention-days needs an integer from 1 to 365.".into())
                        })?;
                    days_set = true;
                }
                "--retention-hours" if !hours_set => {
                    options.retention_hours = args
                        .next()
                        .and_then(|n| n.parse().ok())
                        .filter(|n| (1..=8760).contains(n))
                        .ok_or_else(|| {
                            GatewayError(
                                "--retention-hours needs an integer from 1 to 8760.".into(),
                            )
                        })?;
                    hours_set = true;
                }
                _ => return fail(format!("Unexpected argument {arg:?}.\n{USAGE}")),
            }
        }
        Ok(options)
    }
}

pub fn cli(args: &[String]) -> Result<Exit> {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        return Ok(Exit {
            code: 0,
            result: json!({ "usage": USAGE }),
        });
    }
    let options = Options::parse(args)?;
    let home = trusted_root(zodchi_home()?);
    let profile_packages = profile_packages()?;
    Ok(complete_cleanup_with_retention(
        &home,
        &trusted_root(std::env::temp_dir()),
        Some(&profile_packages),
        &options,
        checks::live_slot_owners,
        None,
        || {
            checks::CheckSlot::maintain_extra_lanes_for_process(&home, || {
                checks::CheckSlot::cache_limit_bytes(&home)
            })
        },
    ))
}

fn complete_cleanup_with_retention(
    home: &Path,
    temp: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    slot_owners: impl Fn() -> Result<Vec<Value>>,
    selection: Option<(&[PathBuf], bool)>,
    retain: impl FnOnce() -> Vec<String>,
) -> Exit {
    let report = match selection {
        Some(selection) => collect_with_selection(
            home,
            temp,
            profile_packages,
            options,
            slot_owners,
            Some(selection),
        ),
        None => collect(home, temp, profile_packages, options, slot_owners),
    };
    let code = if report.errors.is_empty() { 0 } else { 2 };
    let mut result = report.json(options.apply);
    if options.apply {
        let issues = retain();
        if !issues.is_empty() {
            result["extraLaneRetentionIssues"] = json!(issues);
        }
    }
    Exit { code, result }
}

impl checks::CheckSlot {
    #[doc(hidden)]
    pub fn cleanup_maintenance_in(
        home: &Path,
        temp: &Path,
        apply: bool,
        selected_slot_dirs: &[PathBuf],
        nested: bool,
        per_slot_enabled: bool,
    ) -> (bool, Value) {
        let home = trusted_root(home.to_path_buf());
        let temp = trusted_root(temp.to_path_buf());
        let options = Options {
            apply,
            ..Options::default()
        };
        let exit = complete_cleanup_with_retention(
            &home,
            &temp,
            None,
            &options,
            || Ok(Vec::new()),
            Some((selected_slot_dirs, nested)),
            || {
                Self::maintain_extra_lanes_in(
                    &home,
                    selected_slot_dirs,
                    nested,
                    per_slot_enabled,
                    || Self::cache_limit_bytes(&home),
                )
            },
        );
        (exit.code == 0, exit.result)
    }
}

impl Kind {
    pub(super) fn is_external_scratch(self) -> bool {
        matches!(self, Self::Writer | Self::Candidate | Self::CheckTemp)
    }

    pub(super) fn blocks_retirement_on_failure(self) -> bool {
        self.is_external_scratch() || self == Self::WriterGuard
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Writer => "writer-workspace",
            Self::Candidate => "candidate-workspace",
            Self::CheckTemp => "check-temp",
            Self::CheckStage => "check-stage",
            Self::CheckCache => "check-cache",
            Self::BuildCache => "build-cache",
            Self::JournalTemp => "journal-temp",
            Self::WriterGuard => "writer-guard-bin",
            Self::Journal => "journal",
            Self::RetiredJournal => "retired-journal",
            Self::DevBuild => "dev-build",
            Self::Claim => "claim",
            Self::Pending => "pending-application",
        }
    }
}

impl Item {
    pub(super) fn measure(
        path: PathBuf,
        kind: Kind,
        run: Option<&str>,
        reason: &'static str,
        excluded: Option<&Path>,
    ) -> Result<Option<Self>> {
        let Some(meta) = checked(&path)? else {
            return Ok(None);
        };
        let expected = match kind {
            Kind::Claim | Kind::Pending if !meta.is_file() => Some("regular file"),
            Kind::Claim | Kind::Pending => None,
            _ if !meta.is_dir() => Some("directory"),
            _ => None,
        };
        if let Some(expected) = expected {
            return fail(format!("Expected a {expected}: {}", path.display()));
        }
        let bytes = size(&path, meta, excluded)
            .map_err(|e| GatewayError(format!("Cannot measure {}: {e}", path.display())))?;
        Ok(Some(Self {
            path,
            kind,
            run: run.map(String::from),
            bytes,
            reason,
            removed: false,
            moved_to: None,
        }))
    }

    pub(super) fn json(&self) -> Value {
        let mut value = json!({
            "path": self.path.display().to_string(), "kind": self.kind.name(),
            "sizeBytes": self.bytes, "reason": self.reason, "removed": self.removed,
        });
        if let Some(destination) = &self.moved_to {
            value["movedTo"] = json!(destination.display().to_string());
        }
        value
    }
}

impl Report {
    pub(super) fn scanned<T: Default>(&mut self, result: Result<T>) -> T {
        result.unwrap_or_else(|error| {
            self.errors.push(error.0);
            T::default()
        })
    }

    pub(super) fn scanned_external<T: Default>(&mut self, result: Result<T>) -> T {
        // A failed directory listing can hide scratch for any run.
        self.external_scan_failed |= result.is_err();
        self.scanned(result)
    }

    pub(super) fn record(
        &mut self,
        path: PathBuf,
        kind: Kind,
        run: Option<&str>,
        decision: Decision,
    ) {
        let (reason, remove) = match decision {
            Decision::Remove(reason) => (reason, true),
            Decision::Keep(reason) => (reason, false),
        };
        // A separately planned guard is removed before its enclosing journal.
        let excluded = self
            .items
            .last()
            .filter(|item| {
                remove
                    && kind == Kind::Journal
                    && item.kind == Kind::WriterGuard
                    && item.run.as_deref() == run
            })
            .map(|item| item.path.as_path());
        let item = match Item::measure(path, kind, run, reason, excluded) {
            Ok(Some(item)) => item,
            Ok(None) => return,
            Err(error) => {
                if remove && kind.is_external_scratch() {
                    self.incomplete_scratch
                        .insert(id_key(run.expect("run-owned scratch")));
                }
                self.errors.push(error.0);
                return;
            }
        };
        if remove {
            self.items.push(item);
        } else if kind == Kind::RetiredJournal
            || item.bytes > LARGE
            || matches!(reason, LIVE | SCRATCH_INCOMPLETE | AMBIGUOUS_HOME)
        {
            self.kept.push(item);
        }
    }

    pub(super) fn record_writer_guard(
        &mut self,
        dir: &Path,
        id: &str,
        run: &Run,
        decision: Decision,
    ) {
        let Decision::Remove(reason) = decision else {
            return;
        };
        let path = dir.join(writer_guard::BIN);
        match writer_guard::Scratch::scan(&path, run.writer_blocked_tools.as_ref()) {
            Ok(Some(scratch)) => self.items.push(Item {
                path,
                kind: Kind::WriterGuard,
                run: Some(id.to_owned()),
                bytes: scratch.bytes,
                reason,
                removed: false,
                moved_to: None,
            }),
            Ok(None) => {}
            Err(error) => {
                self.incomplete_scratch.insert(id_key(id));
                self.errors.push(error.0);
            }
        }
    }

    pub(super) fn record_removal(
        &mut self,
        index: usize,
        result: Result<()>,
        guard_bytes_freed: Option<u64>,
    ) {
        let item = &mut self.items[index];
        item.removed = result.is_ok();
        if let Some(bytes) = guard_bytes_freed {
            item.bytes = bytes;
            self.freed = self.freed.saturating_add(bytes);
        } else if item.removed && item.moved_to.is_none() {
            self.freed = self.freed.saturating_add(item.bytes);
        }
        if let Err(error) = result {
            if item.kind.blocks_retirement_on_failure() {
                self.incomplete_scratch
                    .insert(id_key(item.run.as_deref().expect("run-owned scratch")));
            }
            self.errors
                .push(format!("{}: {}", item.path.display(), error.0));
        }
    }

    pub(super) fn json(&self, apply: bool) -> Value {
        json!({
            "apply": apply,
            "items": self.items.iter().map(Item::json).collect::<Vec<_>>(),
            "kept": self.kept.iter().map(Item::json).collect::<Vec<_>>(),
            "totalBytes": self.items.iter().map(|item| item.bytes).fold(0u64, u64::saturating_add),
            "bytesFreed": self.freed,
            "errors": self.errors,
        })
    }
}

pub(super) fn collect(
    home: &Path,
    temp: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    slot_owners: impl Fn() -> Result<Vec<Value>>,
) -> Report {
    collect_with_selection(home, temp, profile_packages, options, slot_owners, None)
}

fn collect_with_selection(
    home: &Path,
    temp: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    slot_owners: impl Fn() -> Result<Vec<Value>>,
    selection: Option<(&[PathBuf], bool)>,
) -> Report {
    let runs = Runs::load(home, true).unwrap_or_else(|error| Runs {
        errors: vec![error.0],
        ..Runs::default()
    });
    let packages = Packages::scan(
        home,
        profile_packages,
        options.journals || !runs.retired.is_empty(),
        options.claims,
    );
    let cutoff = now_ms() - i128::from(options.retention_days) * DAY_MS;
    let mut report = Report::default();
    let decide = |kind, id: &str| {
        run_decision(
            kind,
            id,
            runs.get(id),
            &runs,
            &packages,
            cutoff,
            options.journals,
        )
    };
    for (root, kind) in [
        (WRITERS, Kind::Writer),
        (journal::CANDIDATE_WORKSPACES, Kind::Candidate),
    ] {
        for path in report.scanned_external(entries(&home.join(root))) {
            if let Some(id) = name(&path)
                .filter(|id| journal::is_run_id(id))
                .map(String::from)
            {
                report.record(path, kind, Some(&id), decide(kind, &id));
            }
        }
    }
    for (id, path) in
        report.scanned_external(check_temps(temp, |id| runs.by_id.contains_key(&id_key(id))))
    {
        report.record(
            path,
            Kind::CheckTemp,
            Some(&id),
            decide(Kind::CheckTemp, &id),
        );
    }
    collect_check_caches(home, &mut report, &slot_owners);
    collect_check_stages(home, &mut report, &slot_owners);
    collect_build_caches(home, options, &mut report);
    for path in &runs.retired {
        if let Some(decision) = report.scanned(retired_decision(path, &packages).map(Some)) {
            report.record(path.clone(), Kind::RetiredJournal, None, decision);
        }
    }
    for (id, run) in runs.by_id.values() {
        let path = journal::flows_dir(home).join(id);
        if let Some(run) = run {
            report.record_writer_guard(&path, id, run, decide(Kind::WriterGuard, id));
        }
        let mut decision = decide(Kind::Journal, id);
        if matches!(decision, Decision::Remove(_))
            && (report.external_scan_failed || report.incomplete_scratch.contains(&id_key(id)))
        {
            decision = Decision::Keep(SCRATCH_INCOMPLETE);
        }
        // The journal size already includes tmp when the whole journal is removable.
        if matches!(decision, Decision::Keep(_)) {
            report.record(
                path.join("tmp"),
                Kind::JournalTemp,
                Some(id),
                decide(Kind::JournalTemp, id),
            );
        }
        report.record(path, Kind::Journal, Some(id), decision);
    }
    if let Some(builds) = report.scanned(Builds::load(home, &runs).map(Some)) {
        for path in &builds.paths {
            report.record(
                path.clone(),
                Kind::DevBuild,
                None,
                builds.decision(name(path).expect("commit")),
            );
        }
        report.errors.extend(builds.selection_error);
    }
    for (path, kind, decision) in &packages.claim_items {
        report.record(path.clone(), *kind, None, *decision);
    }
    report.errors.extend(runs.errors);
    report.errors.extend(packages.errors);
    if options.apply {
        apply_with_selection(
            home,
            profile_packages,
            options,
            cutoff,
            &mut report,
            &slot_owners,
            selection,
        );
    }
    report
}

#[cfg(test)]
pub(super) fn apply(
    home: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    cutoff: i128,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    apply_with_selection(
        home,
        profile_packages,
        options,
        cutoff,
        report,
        slot_owners,
        None,
    );
}

fn apply_with_selection(
    home: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    cutoff: i128,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
    selection: Option<(&[PathBuf], bool)>,
) {
    // The plan lists external workspaces, check temps and writer stand-ins before their journals.
    let mut failed_writer_caches = BTreeSet::new();
    for index in 0..report.items.len() {
        let item = &mut report.items[index];
        let mut guard_bytes_freed = None;
        let result = match item.kind {
            Kind::BuildCache => {
                let age = Duration::from_secs(u64::from(options.retention_hours) * 3600);
                let work = || sweep_build_cache(&item.path, age, true);
                let guarded = match selection {
                    None => checks::with_idle_slot(home, work),
                    Some((_, true)) => Ok(None),
                    Some((dirs, false)) => {
                        checks::CheckSlot::with_legacy_idle_slot_in(home, dirs, work)
                    }
                };
                match guarded {
                    Ok(Some(bytes)) => {
                        item.bytes = bytes;
                        Ok(())
                    }
                    Ok(None) => fail("the check slot is busy or has an unsettled child"),
                    Err(error) => Err(error),
                }
            }
            Kind::DevBuild => remove_build(home, &item.path),
            Kind::CheckStage => remove_check_stage(home, &item.path, slot_owners),
            Kind::CheckCache
                if item.path.parent() == Some(home.join(checks::CHECKS_DIR).as_path())
                    && name(&item.path).is_some_and(|slug| failed_writer_caches.contains(slug)) =>
            {
                fail("writer cache removal failed; preserving repository record")
            }
            Kind::CheckCache => remove_check_cache(home, &item.path, slot_owners),
            Kind::RetiredJournal => remove_retired_journal(home, profile_packages, &item.path),
            Kind::Claim | Kind::Pending => {
                archive_package(home, profile_packages, &item.path, item.kind)
                    .map(|path| item.moved_to = Some(path))
            }
            Kind::Journal
                if report
                    .incomplete_scratch
                    .contains(&id_key(item.run.as_deref().expect("journal run"))) =>
            {
                fail(SCRATCH_INCOMPLETE)
            }
            _ => remove_run_item(
                home,
                profile_packages,
                item,
                cutoff,
                options.journals,
                &mut guard_bytes_freed,
            ),
        };
        if result.is_err()
            && item.kind == Kind::CheckCache
            && item.path.parent() == Some(home.join("flow-cache").as_path())
        {
            if let Some(slug) = name(&item.path) {
                failed_writer_caches.insert(slug.to_owned());
            }
        }
        report.record_removal(index, result, guard_bytes_freed);
    }
}
