use super::*;

pub(super) fn add_refusal(result: &mut Map<String, Value>, mode: Option<&str>, why: String) {
    if let Some(mode) = mode {
        result.insert("mode".into(), json!(mode));
    } else {
        result.remove("mode");
    }
    result.insert("refused".into(), json!(why));
}

pub(super) fn refused(label: &str, mode: Option<&str>, why: String) -> Exit {
    let mut result = json!({ "label": label, "workflow": WORKFLOW, "version": VERSION, "rounds": [], "openFindings": [], "verifiedBy": "none" });
    add_refusal(result.as_object_mut().expect("refusal object"), mode, why);
    exit_of(result)
}

fn initial_write_claim_refusal(args: &Args, preparation: Option<&Value>) -> Option<String> {
    if let Some(preparation) = preparation {
        let frozen = worktree::frozen_paths(&preparation["testsFirst"]);
        for path in &args.files {
            if frozen.iter().any(|item| worktree::overlaps(path, item)) {
                return Some(format!(
                    "tests-first: frozen path cannot be claimed for writing: {path}"
                ));
            }
        }
    }
    for path in &args.files {
        if args::is_protected(args, path)
            && !args.allow_check_changes.contains(&path.to_lowercase())
        {
            return Some(format!(
                "Protected write claim requires args.allowCheckChanges: {path}."
            ));
        }
    }
    None
}

fn pin_inherited_protected_context(
    history: &mut Value,
    evidence: package_source::RetainedProtectedEdits,
    scrubber: &Scrubber,
    places: &[(String, &str)],
) {
    let mut omitted = evidence.omitted;
    let mut edits = Vec::new();
    for edit in evidence.edits {
        if !review_request::safe_context(
            &edit.path,
            edit.after.as_deref().unwrap_or(""),
            scrubber,
            places,
        ) {
            omitted += 1;
            continue;
        }
        edits.push(json!({ "path": edit.path, "mode": edit.mode, "after": edit.after }));
    }
    let note = "Retained source-run postimages are historical evidence, not write permission.";
    loop {
        let value = json!({ "note": note, "edits": edits, "omitted": omitted });
        if value.to_string().len() <= 16 * 1024 || edits.is_empty() {
            history["ownerApprovedProtectedEdits"] = value;
            break;
        }
        edits.pop();
        omitted += 1;
    }
}

/// Starts a new run from its arguments: the gate, then the journal, the claim and the machine.
pub fn start(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Foreground, require_workflow)
}

pub fn start_detached(raw: &Value, launch: Launch, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Detached(launch), require_workflow)
}

pub fn start_child(raw: &Value, id: &str, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Child(id), require_workflow)
}

pub(crate) fn start_run(
    raw: &Value,
    mode: StartMode<'_>,
    require_workflow: ProjectGate,
) -> Result<Exit> {
    let dry_run = matches!(mode, StartMode::DryRun);
    let label = raw["label"].as_str().unwrap_or("").to_string();
    // Resolve this gate-specific field against Git before journaling the normal execution args.
    let mut package_args = raw.clone();
    let allowances = package_args
        .as_object_mut()
        .and_then(|args| args.remove("allowInputLines"));
    // A null manifest is an absent one, like every other optional field.
    let tests_first = package_args
        .get("testsFirst")
        .is_some_and(|manifest| !manifest.is_null());
    if tests_first {
        if package_args.get("isolated").is_none() {
            package_args["isolated"] = json!(true);
        }
        let (preparation_args, _) = match args::parse_for_preparation(&package_args) {
            Ok(parsed) => parsed,
            Err(why) => return Ok(refused(&label, None, why)),
        };
        if !preparation_args.isolated {
            return Ok(refused(
                &label,
                Some(preparation_args.mode()),
                "tests-first: isolated mode is required".into(),
            ));
        }
        if preparation_args.wave
            || package_args.get("sourceRun").is_some()
            || matches!(mode, StartMode::Child(_))
        {
            return Ok(refused(
                &label,
                Some(preparation_args.mode()),
                "tests-first: source runs and waves are not supported".into(),
            ));
        }
        if dry_run {
            return Ok(refused(
                &label,
                Some(preparation_args.mode()),
                "tests-first: dry run does not prepare a red tree".into(),
            ));
        }
        let repo = std::path::absolute(&preparation_args.repo)?;
        let brief = std::path::absolute(&preparation_args.brief)?;
        package_args["repo"] = json!(claims::norm(&repo.display().to_string())?);
        package_args["brief"] = json!(claims::norm(&brief.display().to_string())?);
    }
    let preparation_input = tests_first.then(|| package_args.clone());
    if let Some(fields) = package_args.as_object_mut() {
        fields.remove("testsFirst");
    }
    let mut args = match args::parse(&package_args) {
        Ok(a) => a,
        Err(why) => return Ok(refused(&label, None, why)),
    };
    let repo = PathBuf::from(&args.repo);
    let git = Git::new(&repo);
    let Ok(brief) = std::fs::read_to_string(&args.brief) else {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!("Cannot read the brief {}", args.brief),
        ));
    };
    let top_raw = git.run(&["rev-parse", "--show-toplevel"]).ok();
    let top = top_raw.as_deref().and_then(|t| claims::norm(t.trim()).ok());
    // The same folder can have two spellings: a short 8.3 name on Windows (RUNNER~1), a linked /var on macOS
    // (/private/var). Compare the canonical paths when the spelled ones differ.
    let same_canonical = top_raw.as_deref().is_some_and(|t| {
        match (
            std::fs::canonicalize(t.trim()),
            std::fs::canonicalize(&repo),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    });
    if !same_canonical
        && top.as_deref().map(|t| claims::fold(&args.repo_norm, t))
            != Some(claims::fold(&args.repo_norm, &args.repo_norm))
    {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!(
                "{} is not the top folder of a Git work tree: code-package reads the protected checks and REVIEW.md from the base commit.",
                args.repo
            ),
        ));
    }
    if git.rev("HEAD^{commit}").is_err() {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!(
                "{} has no commit yet: commit the current state first.",
                args.repo
            ),
        ));
    }
    let Some(branch) = git.branch()? else {
        return Ok(refused(
            &label,
            Some(args.mode()),
            "HEAD is detached: check out the branch the package commits on.".into(),
        ));
    };
    let target_tip = git.rev(&format!("{branch}^{{commit}}"))?;
    let base = match &args.base {
        Some(base) => match git.rev(&format!("{base}^{{commit}}")) {
            Ok(base) => base,
            Err(_) => {
                return Ok(refused(
                    &label,
                    Some(args.mode()),
                    format!("args.base {base} is not a commit of {}.", args.repo),
                ));
            }
        },
        None => target_tip.clone(),
    };
    if tests_first && base != target_tip {
        return Ok(refused(
            &label,
            Some(args.mode()),
            "tests-first: base must be the admitted branch tip".into(),
        ));
    }
    if let Err(error) = require_workflow(&git, &base, WORKFLOW) {
        return Ok(refused(&label, Some(args.mode()), error.0));
    }
    let cfg = Config::new(Some(&repo))?;
    let (scrubber, private_words_binding) = match Scrubber::for_code_package(&cfg, &git, None) {
        Ok(selection) => selection,
        Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
    };
    let allowances = allowances
        .as_ref()
        .map(|value| pin_input_allowances(&git, &base, &args.repo_norm, value, &scrubber))
        .transpose()?;
    let allowed_input_digests = input_allowance_digests(allowances.as_deref().unwrap_or_default())?;
    let omissions = match input_omissions(
        &git,
        &base,
        &args.files,
        &brief,
        &scrubber,
        &allowed_input_digests,
    ) {
        Ok(omissions) => omissions,
        Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
    };
    if !omissions.is_empty() {
        return Ok(refused(
            &label,
            Some(args.mode()),
            input_refusal(&omissions),
        ));
    }
    if let Some(reason) = initial_write_claim_refusal(&args, preparation_input.as_ref()) {
        let places = [
            (args.repo_norm.clone(), "<repo>"),
            (cfg.home.display().to_string(), "<zodchi-home>"),
        ];
        return Ok(refused(
            &label,
            Some(args.mode()),
            scrubber.text(&reason, &places),
        ));
    }
    let (seed, mut history, prior_writers, inherited) = match args.source_run.as_deref() {
        Some(source_id) => {
            let load = || -> Result<_> {
                let source = package_source::Source::load(&cfg.home, &repo, source_id)?;
                let seed = source.seed(&git, &base, &branch, &args.files)?;
                let mut context = source.review_context();
                context["originalBrief"] = json!(String::from_utf8_lossy(source.initial_brief()));
                scrubber.value(
                    &mut context,
                    &[
                        (args.repo_norm.clone(), "<repo>"),
                        (cfg.home.display().to_string(), "<zodchi-home>"),
                    ],
                );
                let evidence = source
                    .retained_owner_protected_edits(&cfg.home, &git, &seed)
                    .unwrap_or(package_source::RetainedProtectedEdits {
                        edits: vec![],
                        omitted: 1,
                    });
                Ok((seed, context, source.writers()?, Some(evidence)))
            };
            match load() {
                Ok(source) => source,
                Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
            }
        }
        None => (base.clone(), Value::Null, vec![], None),
    };
    let explicit_context = match review_context(&git, &seed, &args.review_context) {
        Ok(context) => context,
        Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
    };
    let automatic_context =
        plan_automatic_context(&git, &args, &target_tip, &base, &explicit_context)?;
    // check-ignore takes path names, and refuses the literal pathspec mode the engine's other calls run in.
    match git
        .output(
            &["check-ignore", "-q", "--", ".agent-tmp/gateway/"],
            &[("GIT_LITERAL_PATHSPECS", "0".into())],
            None,
        )?
        .status
        .code()
    {
        Some(0) => {}
        Some(1) => {
            return Ok(refused(
                &label,
                Some(args.mode()),
                format!(
                    "{} does not ignore .agent-tmp/, so the gateway would refuse this package's calls. Add \".agent-tmp/\" to its .gitignore and commit it first.",
                    args.repo
                ),
            ));
        }
        _ => {
            return Ok(refused(
                &label,
                Some(args.mode()),
                "Git could not check the ignore rules of the repository.".into(),
            ));
        }
    }
    let dirty = if tests_first {
        Git::with_preview(|| git.dirty())?
    } else {
        git.dirty()?
    };
    let overlap: Vec<String> = dirty
        .iter()
        .filter(|d| {
            args.files
                .iter()
                .any(|f| f.to_lowercase() == d.to_lowercase())
        })
        .cloned()
        .collect();
    if !overlap.is_empty() {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!(
                "Uncommitted changes in package files: {}. Commit or stash them first.",
                overlap.join(", ")
            ),
        ));
    }
    // A claim names files, each by itself: a folder would take in whatever lies under it.
    for f in &args.files {
        let folder = std::fs::symlink_metadata(repo.join(f)).is_ok_and(|m| m.is_dir())
            || git
                .entry_at(&base, f)?
                .is_some_and(|(_, kind, _)| kind == "tree");
        if folder {
            return Ok(refused(
                &label,
                Some(args.mode()),
                format!(
                    "args.files names files only; {f} is a folder. List the files of the package one by one."
                ),
            ));
        }
    }
    let review_md = git
        .show(&base, "REVIEW.md")?
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    // With a flow server the Codex steps run there: the local Codex sign-in and roles are not needed for them, and
    // the server's roles and sign-in are asked below, before the claim.
    let server = executor::flow_server(&cfg);
    if args.agent && server.is_some() {
        return Ok(refused(&label, Some(args.mode()), "Agent mode needs the local Codex gateway for its writable workspace. This installation has a Flow server configured.".into()));
    }
    let table = match models::table(&cfg, &repo, &args.models) {
        Ok(t) => t,
        Err(why) => return Ok(refused(&label, Some(args.mode()), why)),
    };
    let codex = match &server {
        None => models::local_codex_usable(&cfg),
        Some(_) => Ok(()),
    };
    let (writer, reviewer, skipped) = match models::resolve_pair(
        &table,
        &codex,
        args.writer_role(),
        args.agent,
        &prior_writers,
        dry_run,
    ) {
        Ok(p) => p,
        Err(models::ResolveError::Unavailable(why)) => {
            return Ok(refused(&label, Some(args.mode()), why));
        }
        Err(models::ResolveError::PreflightRequired(why)) => {
            return Ok(Exit {
                code: 1,
                ..refused(&label, Some(args.mode()), why)
            });
        }
    };
    let repair_confirmer = if package_args.get("reviewRepair") == Some(&json!(true)) {
        match super::review_request::review_repair_request::resolve_repair_confirmer(
            &table,
            &reviewer,
            || codex.clone(),
        ) {
            Ok((pick, _)) => Some(pick),
            Err(why) => return Ok(refused(&label, Some(args.mode()), why)),
        }
    } else {
        None
    };
    let writer_gateway_role = if args.agent {
        agent::ROLE
    } else {
        WRITER_GATEWAY_ROLE
    };
    let on_server = |p: &Pick| server.is_some() && p.provider == "codex";
    if !(on_server(&writer)
        && on_server(&reviewer)
        && repair_confirmer.as_ref().is_none_or(on_server))
    {
        for name in [writer_gateway_role, REVIEWER_GATEWAY_ROLE] {
            let role = load_role(&cfg, name, &Overrides::default()).and_then(|role| {
                if name == agent::ROLE {
                    agent::check_writer_role(&role)
                } else {
                    Ok(())
                }
            });
            if let Err(e) = role {
                return Ok(refused(
                    &label,
                    Some(args.mode()),
                    format!("The gateway role {name} is unavailable for this package: {e}"),
                ));
            }
        }
    }
    let mut preview_origin = None;
    if let Some(url) = server.as_ref().filter(|_| {
        on_server(&writer)
            || on_server(&reviewer)
            || repair_confirmer.as_ref().is_some_and(on_server)
    }) {
        let url = if dry_run {
            let Some((endpoint, origin)) = preview_server(url) else {
                return Ok(refused(&label, Some(args.mode()), "The flow server named in flow.json (\"server\") needs an HTTP or HTTPS origin.".into()));
            };
            preview_origin = Some(origin);
            endpoint
        } else {
            url.clone()
        };
        let server = executor::server::Server::new(cfg.clone(), url.clone());
        if let Err(error) = server.preflight(&[WRITER_GATEWAY_ROLE, REVIEWER_GATEWAY_ROLE]) {
            let why = match &preview_origin {
                Some(origin) => error.0.replace(url.trim_end_matches('/'), origin),
                None => error.0,
            };
            return Ok(refused(&label, Some(args.mode()), why));
        }
    }
    let executors = if server.is_some() {
        "codex via server"
    } else {
        "codex only"
    };
    let id = match mode {
        StartMode::Child(id) => id.to_string(),
        _ => journal::new_run_id(),
    };
    let browser = match &args.browser {
        Some((variable, path)) => match gateway::pin_browser(variable, Path::new(path)) {
            Ok(pin) => pin,
            Err(why) => return Ok(refused(&label, Some(args.mode()), why)),
        },
        None => Value::Null,
    };
    if let Some(evidence) = inherited {
        let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
        let places = private_places(
            &cfg,
            &args,
            &journal::flows_dir(&cfg.home).join(&id),
            &check_paths,
            &browser,
        );
        pin_inherited_protected_context(&mut history, evidence, &scrubber, &places);
    }
    let screening = json!({ "brief": "screened", "files": "screened", "agentWorkspace": args.agent.then_some("not screened") });
    let is_child = matches!(mode, StartMode::Child(_));
    if let Some(preparation_input) = preparation_input {
        let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
        let places = private_places(
            &cfg,
            &args,
            &journal::flows_dir(&cfg.home).join(&id),
            &check_paths,
            &browser,
        );
        let interface = preparation_input["testsFirst"]["interface"]["text"]
            .as_str()
            .unwrap_or("");
        if !scrubber.input_matches(interface).is_empty()
            || !interface
                .lines()
                .eq(scrubber.text(interface, &places).split('\n'))
            || input_attachment(interface, &places) != interface.as_bytes()
        {
            return Ok(refused(
                &label,
                Some(args.mode()),
                "tests-first: interface cannot be delivered unchanged".into(),
            ));
        }
        let artifacts = Path::new(&args.brief)
            .parent()
            .ok_or_else(|| GatewayError("tests-first: invalid manifest".into()))?
            .join("artifacts");
        let request = tests_first::Preparation {
            raw: &preparation_input,
            git: &git,
            parent: &base,
            artifacts: &artifacts,
            home: &cfg.home,
        };
        if let Err(error) = tests_first::admit(&request) {
            return Ok(refused(&label, Some(args.mode()), error.0));
        }
        let parent_tree = git.rev(&format!("{base}^{{tree}}"))?;
        let mut inputs = json!({
            "args": package_args, "argsSha256": args_digest(raw), "brief": args.brief,
            "briefSha256": sha256_hex(&brief), "reviewMd": review_md.is_some(),
        });
        if let Some(receipts) = allowances {
            inputs["allowInputLines"] = json!(receipts);
        }
        let mut pending = json!({
            "privateWordsBinding": private_words_binding,
            "runId": id, "workflow": WORKFLOW, "version": VERSION, "mode": args.mode(),
            "patchSchema": 2, "release": env!("CARGO_PKG_VERSION"), "createdAt": iso(),
            "repo": args.repo, "branch": branch, "isolated": true,
            "history": history, "priorWriters": prior_writers, "screening": screening,
            "automaticReviewContextVersion": 1, "reviewGapContextVersion": 1,
            "automaticReviewContext": automatic_context, "inputs": inputs,
            "pair": { (args.writer_role()): writer.to_json(), "reviewer": reviewer.to_json(), "skipped": skipped },
            "reviewContext": args.review_context, "browser": browser,
            "policy": { "rounds": args.rounds, "fixes": args.fixes, "protected": args::BUILTIN_PROTECTED,
                "protect": args.protect, "allowCheckChanges": args.allow_check_changes,
                "extendClaim": args.extend_claim, "checkTimeoutMin": args.check_timeout_min,
                "continuations": args.continuations, "executors": executors,
                "checksEnvironment": "exported candidate tree, reduced environment" },
            "testsFirstReceipt": { "version": 1, "state": "pending", "parent": base,
                "parentTree": parent_tree, "preparationInput": preparation_input,
                "artifacts": artifacts },
        });
        if let Some(pick) = &repair_confirmer {
            if let Err(why) = super::review_request::review_repair_request::pin_repair_confirmer(
                &mut pending,
                pick,
            ) {
                return Ok(refused(&label, Some(args.mode()), why));
            }
        }
        starting_check::pin_new(&mut pending, true);
        let mut journal = Journal::create(&cfg.home, &id, &pending)?;
        cut("tests-first bootstrap");
        journal.write_text("brief.md", &brief)?;
        if let Some(text) = &review_md {
            journal.write_text("REVIEW.base.md", text)?;
        }
        journal.write_text("initialized", "1\n")?;
        if let Err(error) = restore_child_context(&journal, &pending, &git, &id) {
            let mut exit = refused(&label, Some(args.mode()), error.0);
            exit.result["runId"] = json!(id);
            exit.result["next"] = json!(format!(
                "Resume with zodchi flow code-package --resume {id}."
            ));
            return Ok(exit);
        }
        if let StartMode::Detached(launch) = mode {
            return launch(&journal, &id);
        }
        let lock = journal.lock()?;
        journal.load()?;
        let saved = journal.read_value("run.json").ok_or_else(|| {
            GatewayError("tests-first: red evidence is missing or inconsistent".into())
        })?;
        let run =
            match tests_first_lifecycle::activate(&git, &cfg.home, &mut journal, &saved, &args) {
                Ok(run) => run,
                Err(error) => {
                    let mut exit = refused(&label, Some(args.mode()), error.0);
                    exit.result["runId"] = json!(id);
                    exit.result["next"] = json!(format!(
                        "Resume with zodchi flow code-package --resume {id}."
                    ));
                    return Ok(exit);
                }
            };
        let verified = tests_first_lifecycle::verify_ready(&git, &journal, &run)
            .and_then(|()| restore_child_context(&journal, &run, &git, &id));
        if let Err(error) = verified {
            let mut exit = refused(&label, Some(args.mode()), error.0);
            exit.result["runId"] = json!(id);
            exit.result["next"] = json!(format!(
                "Resume with zodchi flow code-package --resume {id}."
            ));
            return Ok(exit);
        }
        let active_args = args::parse(&run["inputs"]["args"]).map_err(GatewayError)?;
        let machine = Run::new(
            id,
            active_args,
            cfg,
            git,
            journal,
            &run,
            brief,
            review_md,
            scrubber,
        )?;
        let exit = machine.machine();
        drop(lock);
        return exit;
    }
    let explicit = if dry_run {
        None
    } else {
        automatic_branch::explicit(&cfg.home, &args, &base, is_child)?
    };
    let scope = (!dry_run && explicit.is_none())
        .then(|| automatic_branch::Scope::new(&cfg.home, &git, &branch))
        .transpose()?;
    let admission_lock = scope
        .as_ref()
        .map(automatic_branch::Scope::lock)
        .transpose()?;
    let (admission, peers) = match &scope {
        Some(scope) => scope.decide(&git, &id)?,
        None => (explicit.unwrap_or(Value::Null), vec![]),
    };
    let grouped = admission["mode"] == "grouped";
    if grouped {
        // The pin carries effective args for readers of the immutable candidate.
        // The digest below preserves the identity of the original caller input.
        package_args["wave"] = json!(true);
        package_args["isolated"] = json!(true);
        let effective = package_args.as_object_mut().expect("parsed package args");
        for field in ["setup", "checks", "verify"] {
            effective.remove(field);
        }
        args = args::parse(&package_args).map_err(GatewayError)?;
    }
    let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
    let (levels, mut verify_plan) =
        match verify::levels::Policy::admit(&git, &base, &seed, &args, &check_paths).and_then(
            |admitted| match admitted {
                Some((policy, plan)) => Ok((Some(policy), plan)),
                None if grouped && !git.exists_at(&base, verify::CONFIG)? => {
                    Ok((None, verify::Plan::legacy(&args)))
                }
                None => {
                    let trust = if grouped { &base } else { &seed };
                    verify::Plan::load(&git, trust, &args, &check_paths).map(|plan| (None, plan))
                }
            },
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
        };
    if grouped {
        verify_plan.setup.clear();
    }
    if args.wave {
        verify_plan.verify.clear();
        verify_plan.full_local.clear();
        verify_plan.full_in_ci = false;
    }
    if !verify_plan.setup.is_empty()
        || !verify_plan.checks.is_empty()
        || !verify_plan.verify.is_empty()
        || !verify_plan.full_local.is_empty()
    {
        if let Err(error) = checks::preflight() {
            return Ok(refused(&label, Some(args.mode()), error.0));
        }
    }
    if let Err(error) = checks::preflight_tools(&verify_plan.project().tools) {
        return Ok(refused(&label, Some(args.mode()), error.0));
    }
    // A preview leaves the shared gate before creating the journal, launching a worker, or claiming the files.
    if dry_run {
        let dir = claims::claims_dir(&args.repo_norm);
        let conflicts = claims::preview_conflicts(&dir, &label, &id, &claim_keys(&args.files));
        if !conflicts.is_empty() {
            let mut exit = refused(&label, Some(args.mode()), claim_refusal(&dir, &conflicts));
            exit.result["conflicts"] = json!(conflicts);
            return Ok(exit);
        }
        let places = private_places(
            &cfg,
            &args,
            &journal::flows_dir(&cfg.home).join(&id),
            &check_paths,
            &browser,
        );
        let prompt = preview_writer_prompt(
            &args,
            &verify_plan,
            &id,
            &browser,
            &git,
            &seed,
            &brief,
            &history,
            &places,
        )?;
        return Ok(Exit {
            code: 0,
            result: json!({
                "dryRun": true, "label": args.label, "repo": args.repo, "branch": branch, "base": base,
                "automaticReviewContext": automatic_context, "files": args.files, "protected": args.protected_paths(), "allowCheckChanges": args.allow_check_changes_display,
                "models": {
                    (args.writer_role()): preview_pick(&writer, preview_origin.as_deref()),
                    "reviewer": preview_pick(&reviewer, preview_origin.as_deref()),
                },
                "prompt": prompt, "screening": screening, "checks": verify_plan.checks, "verify": verify_plan.verify,
                "budget": { "rounds": args.rounds, "fixes": args.fixes, "continuations": args.continuations },
            }),
        });
    }
    let mut inputs = json!({ "args": package_args, "brief": args.brief, "briefSha256": sha256_hex(&brief), "reviewMd": review_md.is_some() });
    if let Some(receipts) = allowances {
        inputs["allowInputLines"] = json!(receipts);
    }
    if inputs.get("allowInputLines").is_some() || grouped {
        inputs["argsSha256"] = json!(args_digest(raw));
    }
    let mut run = json!({
        "privateWordsBinding": private_words_binding,
        "runId": id, "workflow": WORKFLOW, "version": VERSION, "mode": args.mode(), "patchSchema": 2,
        "release": env!("CARGO_PKG_VERSION"), "createdAt": iso(),
        "repo": args.repo, "base": base, "automaticReviewContextVersion": 1, "reviewGapContextVersion": 1, "automaticReviewContext": automatic_context, "branch": branch, "isolated": args.isolated,
        "seed": seed, "history": history, "priorWriters": prior_writers,
        "screening": screening,
        "branchAdmission": admission,
        "inputs": inputs,
        "pair": { (args.writer_role()): writer.to_json(), "reviewer": reviewer.to_json(), "skipped": skipped },
        "verificationMode": if levels.is_some() { verify::levels::MODE } else { "legacy" },
        "verificationPlan": verify_plan.to_json(), "reviewContext": args.review_context, "browser": browser,
        "policy": { "rounds": args.rounds, "fixes": args.fixes, "protected": args::BUILTIN_PROTECTED,
            "protect": args.protect, "allowCheckChanges": args.allow_check_changes, "extendClaim": args.extend_claim,
            "checkTimeoutMin": args.check_timeout_min, "continuations": args.continuations,
            "executors": executors, "checksEnvironment": "exported candidate tree, reduced environment" },
    });
    if let Some(pick) = &repair_confirmer {
        if let Err(why) =
            super::review_request::review_repair_request::pin_repair_confirmer(&mut run, pick)
        {
            return Ok(refused(&label, Some(args.mode()), why));
        }
    }
    starting_check::pin_new(&mut run, levels.is_some() && !verify_plan.checks.is_empty());
    if let Some(policy) = levels {
        run["verificationPolicy"] = policy.pin();
    }
    let mut journal = Journal::create(&cfg.home, &id, &run)?;
    if is_child {
        cut("code-package context");
    }
    journal.write_text("brief.md", &brief)?;
    if let Some(text) = &review_md {
        journal.write_text("REVIEW.base.md", text)?;
    }
    if is_child {
        journal.write_text("initialized", "1\n")?;
    }
    if let Some(scope) = &scope {
        scope.record_overlap(peers)?;
    }
    eprintln!(
        "zodchi flow: package {id} admission is {} ({})",
        admission["mode"].as_str().unwrap_or_default(),
        admission["reason"].as_str().unwrap_or_default()
    );
    if let StartMode::Detached(launch) = mode {
        let mut exit = launch(&journal, &id)?;
        exit.result["branchAdmission"] = admission;
        return Ok(exit);
    }
    let lock = journal.lock()?;
    drop(admission_lock);
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        return Ok(exit_of(result));
    }
    let home = cfg.home.clone();
    let machine = Run::new(
        id.clone(),
        args,
        cfg,
        git,
        journal,
        &run,
        brief,
        review_md,
        scrubber,
    )?;
    let exit = machine.machine();
    drop(lock);
    automatic_branch::finish(&home, &run, &id, exit?)
}

fn resume_scrubber(cfg: &Config, git: &Git, run: &Value) -> Result<Scrubber> {
    match run.get("privateWordsBinding") {
        Some(binding) => Ok(Scrubber::for_code_package(cfg, git, Some(binding))?.0),
        None => Scrubber::new(cfg),
    }
}

pub(super) fn restore_child_context(
    journal: &Journal,
    run: &Value,
    git: &Git,
    id: &str,
) -> Result<()> {
    let inputs = &run["inputs"];
    if !run["testsFirstReceipt"].is_null() {
        return super::worktree::tests_first_context(journal, run, git);
    }
    let brief_path = inputs["brief"]
        .as_str()
        .ok_or_else(|| GatewayError(format!("Run {id} has no brief path in its run.json.")))?;
    let brief_problem = || {
        format!(
            "The brief of run {id} ({brief_path}) has changed or gone missing since the run started"
        )
    };
    let brief = std::fs::read_to_string(brief_path)
        .map_err(|error| GatewayError(format!("{} ({error}).", brief_problem())))?;
    if inputs["briefSha256"] != sha256_hex(&brief) {
        return fail(format!("{}.", brief_problem()));
    }
    let review_md = if inputs["reviewMd"] == json!(true) {
        let base = run["base"]
            .as_str()
            .filter(|base| !base.is_empty())
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no base commit for REVIEW.md in its run.json."
                ))
            })?;
        let cannot_read = |reason: &str| {
            GatewayError(format!(
                "The base REVIEW.md of run {id} in commit {base} ({}) cannot be read ({reason}).",
                git.root.display(),
            ))
        };
        let bytes = git
            .show(base, "REVIEW.md")
            .map_err(|error| cannot_read(&error.0))?
            .ok_or_else(|| cannot_read("no regular REVIEW.md in the commit"))?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        None
    };

    journal.write_text("brief.md", &brief)?;
    if let Some(text) = &review_md {
        journal.write_text("REVIEW.base.md", text)?;
    }
    journal.write_text("initialized", "1\n")?;
    Ok(())
}

enum ManualRerun<'a> {
    Append,
    RepairRun,
    WrongStop(Option<&'a str>),
    ExpertAlreadyRequested,
}

fn classify_manual_rerun<'a>(journal: &'a Journal, run: &Value, step: &str) -> ManualRerun<'a> {
    if run["inputs"]["args"]["reviewRepair"] == true
        || journal.events().iter().any(|event| {
            ["kind", "step", "writerStep"].iter().any(|field| {
                event[*field]
                    .as_str()
                    .is_some_and(|value| value.starts_with("rr "))
            })
        })
    {
        return ManualRerun::RepairRun;
    }
    let last = journal.last_event();
    if !last.is_some_and(|event| event["kind"] == "stop" && event["step"] == step) {
        return ManualRerun::WrongStop(last.and_then(|event| event["step"].as_str()));
    }
    if journal.events().iter().any(|event| {
        event["kind"] == "intent" && event["step"] == step && event["expertAnswerSeq"].is_number()
    }) {
        return ManualRerun::ExpertAlreadyRequested;
    }
    ManualRerun::Append
}

fn record_manual_rerun(journal: &mut Journal, run: &Value, step: &str) -> Result<()> {
    if step == starting_check::STEP {
        return Err(GatewayError(
            "Resume starting checks without --rerun to reconcile the saved attempt.".into(),
        ));
    }
    match classify_manual_rerun(journal, run, step) {
        ManualRerun::Append => {
            journal.append(json!({ "kind": "rerun", "step": step }))?;
            Ok(())
        }
        ManualRerun::RepairRun => Err(GatewayError("--rerun is not supported for reviewer-repair runs. Resume without --rerun to reconcile the saved state, or close the run.".into())),
        ManualRerun::WrongStop(last) => Err(GatewayError(format!(
            "--rerun names the step the run stopped at ({}); {step:?} is not it.",
            last.unwrap_or("none: the run did not stop at a step")
        ))),
        ManualRerun::ExpertAlreadyRequested => Err(GatewayError(format!("An expert request already exists for {step}; resume without --rerun to reconcile it."))),
    }
}

pub(super) enum ResumeDispatch {
    Saved(Value),
    Machine,
}

pub(super) fn resume_dispatch(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    rerun: Option<&str>,
) -> Result<ResumeDispatch> {
    if let Some(done) = journal.read_value("result.json") {
        if !journal
            .events()
            .iter()
            .any(|event| event["kind"] == "finished")
        {
            starting_check::guard_saved_result(journal, run)?;
        }
        if rerun.is_some() {
            return Err(GatewayError(format!(
                "Run {id} has finished; there is nothing to run again."
            )));
        }
        return Ok(ResumeDispatch::Saved(done));
    }
    if let Some(step) = rerun {
        record_manual_rerun(journal, run, step)?;
    }
    Ok(ResumeDispatch::Machine)
}

/// Resumes a run from its journal. `args`, when given, must be the arguments the run started with; `rerun` names the
/// step the run stopped at, to run it again under a new key.
pub fn resume(id: &str, given: Option<&Value>, rerun: Option<&str>) -> Result<Exit> {
    let home = Config::new(None).map(|c| c.home)?;
    let (mut journal, mut run) = Journal::open(&home, id)?;
    if run["workflow"] != json!(WORKFLOW) || run["version"] != json!(VERSION) {
        return Err(GatewayError(format!(
            "Run {id} is {} v{}; this engine runs {WORKFLOW} v{VERSION}.",
            run["workflow"], run["version"]
        )));
    }
    if run.get("testsFirstReceipt").is_none()
        && given.is_some_and(|value| !args_match(&run["inputs"], value))
    {
        return Err(GatewayError(format!(
            "The args differ from those run {id} started with; resume without --args, or start a new run."
        )));
    }
    let lock = journal.lock()?;
    journal.load()?;
    run = journal
        .read_value("run.json")
        .ok_or_else(|| GatewayError("Cannot read run.json.".into()))?;
    if rerun.is_none()
        && journal
            .events()
            .iter()
            .any(|event| event["kind"] == "finished")
    {
        if let Some(result) = journal.read_value("result.json") {
            let exit = exit_of(result);
            drop(lock);
            // A finished run still goes through branch admission (an approved grouped run is queued).
            return if !run["testsFirstReceipt"].is_null() {
                Ok(exit)
            } else {
                automatic_branch::finish(&home, &run, id, exit)
            };
        }
    }
    let source_repo = run["repo"]
        .as_str()
        .filter(|repo| Path::new(repo).is_absolute())
        .ok_or_else(|| GatewayError("The workflow private-words binding is invalid.".into()))?;
    let source_git = Git::new(Path::new(source_repo));
    let source_cfg = Config::new(Some(Path::new(source_repo)))?;
    let scrubber = resume_scrubber(&source_cfg, &source_git, &run)?;
    let lifecycle = journal.events().iter().any(|event| {
        event["kind"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("tests-first "))
    });
    if !run["testsFirstReceipt"].is_null() || lifecycle {
        run = journal.read_value("run.json").ok_or_else(|| {
            GatewayError("tests-first: red evidence is missing or inconsistent".into())
        })?;
        if run.get("testsFirstReceipt").is_none() {
            let mut exit = refused(
                run["inputs"]["args"]["label"].as_str().unwrap_or(""),
                run["mode"].as_str(),
                "tests-first: red evidence is missing or inconsistent".into(),
            );
            exit.result["runId"] = json!(id);
            exit.result["next"] = json!(format!(
                "Resume with zodchi flow code-package --resume {id}."
            ));
            return Ok(exit);
        }
        if given.is_some_and(|value| !args_match(&run["inputs"], value)) {
            return Err(GatewayError(format!(
                "The args differ from those run {id} started with; resume without --args, or start a new run."
            )));
        }
        let repo = run["repo"]
            .as_str()
            .filter(|repo| Path::new(repo).is_absolute())
            .ok_or_else(|| {
                GatewayError("tests-first: red evidence is missing or inconsistent".into())
            })?;
        let git = Git::new(Path::new(repo));
        if run["testsFirstReceipt"]["state"] == "pending" {
            if rerun.is_some() {
                return Err(GatewayError(
                    "tests-first: resume red activation without --rerun".into(),
                ));
            }
            let outcome = (|| -> Result<Value> {
                restore_child_context(&journal, &run, &git, id)?;
                let args = args::parse(&run["inputs"]["args"]).map_err(GatewayError)?;
                tests_first_lifecycle::activate(&git, &home, &mut journal, &run, &args)
            })();
            run = match outcome {
                Ok(run) => run,
                Err(error) => {
                    let mut exit = refused(
                        run["inputs"]["args"]["label"].as_str().unwrap_or(""),
                        run["mode"].as_str(),
                        error.0,
                    );
                    exit.result["runId"] = json!(id);
                    exit.result["next"] = json!(format!(
                        "Resume with zodchi flow code-package --resume {id}."
                    ));
                    return Ok(exit);
                }
            };
        }
        let verified = tests_first_lifecycle::verify_ready(&git, &journal, &run)
            .and_then(|()| restore_child_context(&journal, &run, &git, id));
        if let Err(error) = verified {
            let mut exit = refused(
                run["inputs"]["args"]["label"].as_str().unwrap_or(""),
                run["mode"].as_str(),
                error.0,
            );
            exit.result["runId"] = json!(id);
            exit.result["next"] = json!(format!(
                "Resume with zodchi flow code-package --resume {id}."
            ));
            return Ok(exit);
        }
    }
    let raw = run["inputs"]["args"].clone();
    // The repository is the one the run pinned (an absolute path), whatever folder the resume is started from.
    let mut pinned = raw.clone();
    let Some(repo) = run["repo"]
        .as_str()
        .filter(|r| std::path::Path::new(r).is_absolute())
    else {
        return Err(GatewayError(format!(
            "Run {id} has no absolute repository in its run.json."
        )));
    };
    pinned["repo"] = json!(repo);
    let args = args::parse(&pinned).map_err(GatewayError)?;
    if journal
        .events()
        .iter()
        .any(|event| event["kind"] == "rerun" && event["answerType"] == "post-expert")
    {
        if rerun.is_some() {
            return fail("Post-expert owner answer is invalid.");
        }
        let cfg = Config::new(Some(Path::new(repo)))?;
        let project = Git::new(Path::new(repo));
        let stage = Git::new(&candidate_workspace(&home, id));
        let writer = if args.agent {
            let prepared = journal
                .events()
                .iter()
                .rev()
                .find(|event| event["kind"] == "writer prepared" && event["step"] == "expert round")
                .ok_or_else(|| {
                    GatewayError("Post-expert workspace baseline does not match.".into())
                })?;
            let root = prepared["snapshot"]["workspace"]
                .as_str()
                .map(PathBuf::from)
                .ok_or_else(|| {
                    GatewayError("Post-expert workspace baseline does not match.".into())
                })?;
            if root.parent() != Some(cfg.home.join("flow-writers").join(id).as_path()) {
                return fail("Post-expert workspace baseline does not match.");
            }
            Some(Git::new(&root))
        } else {
            None
        };
        let mut workspaces = vec![super::run_loop::post_expert::Workspace {
            name: "stage",
            git: &stage,
        }];
        if let Some(writer) = writer.as_ref() {
            workspaces.push(super::run_loop::post_expert::Workspace {
                name: "writer",
                git: writer,
            });
        }
        let exit = super::run_loop::post_expert::resume_post_expert(
            &mut journal,
            &run,
            id,
            &project,
            &workspaces,
            |journal| accept_writer_jobs(&cfg, journal, journal.events(), None),
            |point| {
                match point {
                    super::run_loop::post_expert::Point::SnapshotDurable => {
                        cut("post-expert snapshot")
                    }
                    super::run_loop::post_expert::Point::ClaimReleased => {
                        cut("post-expert claim released")
                    }
                    super::run_loop::post_expert::Point::ProbePath
                    | super::run_loop::post_expert::Point::ReadPath => {}
                }
                Ok(())
            },
        )?
        .ok_or_else(|| GatewayError("Post-expert preservation records conflict.".into()))?;
        drop(lock);
        return Ok(exit);
    }
    if let ResumeDispatch::Saved(done) = resume_dispatch(&mut journal, &run, id, rerun)? {
        let exit = finish_result(&mut journal, &args, id, done);
        drop(lock);
        return if !run["testsFirstReceipt"].is_null() {
            exit
        } else {
            automatic_branch::finish(&home, &run, id, exit?)
        };
    }
    let repo = PathBuf::from(&args.repo);
    let cfg = Config::new(Some(&repo))?;
    let git = Git::new(&repo);
    let brief_file = journal.file("brief.md");
    let missing = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    // A child can be cut after the journal was created, before it wrote its context.
    if journal.events().is_empty() && missing(&brief_file) && missing(&journal.file("initialized"))
    {
        restore_child_context(&journal, &run, &git, id)?;
    }
    let brief = std::fs::read_to_string(&brief_file).map_err(|e| {
        GatewayError(format!(
            "The brief of run {id} ({}) cannot be read: {e}",
            brief_file.display()
        ))
    })?;
    let review_md = if run["inputs"]["reviewMd"] == json!(true) {
        let file = journal.file("REVIEW.base.md");
        Some(std::fs::read_to_string(&file).map_err(|e| GatewayError(format!("The base REVIEW.md of run {id} ({}) cannot be read: {e}; the review would lose the owner's criteria.", file.display())))?)
    } else {
        None
    };
    let r = Run::new(
        id.to_string(),
        args,
        cfg,
        git,
        journal,
        &run,
        brief,
        review_md,
        scrubber,
    )?;
    let exit = r.machine();
    drop(lock);
    if !run["testsFirstReceipt"].is_null() {
        exit
    } else {
        automatic_branch::finish(&home, &run, id, exit?)
    }
}

impl Run {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        id: String,
        mut args: Args,
        cfg: Config,
        git: Git,
        journal: Journal,
        run: &Value,
        brief: String,
        review_md: Option<String>,
        scrubber: Scrubber,
    ) -> Result<Run> {
        args.allow_owner_check_changes(journal.events());
        let base = run["base"].as_str().unwrap_or("").to_string();
        let seed = run["seed"].as_str().unwrap_or(&base).to_string();
        let history = run["history"].clone();
        let writer = Pick::from_json(&run["pair"][args.writer_role()]);
        let reviewer = Pick::from_json(&run["pair"]["reviewer"]);
        let mut out = Map::new();
        out.insert("label".into(), json!(args.label));
        out.insert("mode".into(), json!(args.mode()));
        out.insert("workflow".into(), json!(WORKFLOW));
        out.insert("version".into(), json!(VERSION));
        out.insert("runId".into(), json!(id));
        out.insert("journal".into(), json!(journal.dir.display().to_string()));
        out.insert("base".into(), json!(base));
        if let Some(screening) = run.get("screening") {
            out.insert("screening".into(), screening.clone());
        }
        if let Some(admission) = run.get("branchAdmission") {
            out.insert("branchAdmission".into(), admission.clone());
        }
        if let Some(source) = &args.source_run {
            out.insert("sourceRun".into(), json!(source));
            out.insert("seed".into(), json!(seed));
        }
        out.insert("models".into(), json!({ (args.writer_role()): writer.to_json(), models::REVIEWER_ROLE: reviewer.to_json() }));
        out.insert("skipped".into(), run["pair"]["skipped"].clone());
        out.insert("rounds".into(), json!([]));
        out.insert("openFindings".into(), json!([]));
        out.insert("verifiedBy".into(), json!("none"));
        let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
        let (levels, verify_plan) =
            match verify::levels::Policy::from_run(&git, &base, &seed, run, &args, &check_paths)? {
                Some((policy, plan)) => (Some(policy), plan),
                None => (None, verify::Plan::from_run(run, &args)?),
            };
        let (git, project, branch) = if args.isolated {
            let stage = candidate_workspace(&cfg.home, &id);
            out.insert("workspace".into(), json!(stage));
            out.insert("targetBranch".into(), run["branch"].clone());
            (Git::new(&stage), Some(git), candidate::BRANCH.to_string())
        } else {
            (git, None, run["branch"].as_str().unwrap_or("").to_string())
        };
        let allowed_input_digests = match run["inputs"].get("allowInputLines") {
            Some(value) => input_allowance_digests(value.as_array().ok_or_else(|| {
                GatewayError("The journal has invalid input line allowances.".into())
            })?)?,
            None => HashSet::new(),
        };
        Ok(Run {
            scrubber,
            claims_dir: claims::claims_dir(&args.repo_norm),
            claimed: args.files.clone(),
            head: seed.clone(),
            branch,
            patch_schema: if run["patchSchema"] == json!(2) {
                PATCH_SCHEMA_V2
            } else {
                PATCH_SCHEMA_V1
            },
            verify_plan,
            levels,
            check_paths,
            allowed_input_digests,
            browser: run["browser"].clone(),
            id,
            args,
            cfg,
            git,
            project,
            journal,
            base,
            seed,
            history,
            brief,
            review_md,
            writer,
            reviewer,
            out,
            review_number: 0,
            gaps: vec![],
            keep_claim: false,
            claim_status: "stopped",
            questions: vec![],
            changed: vec![],
            exec: vec![],
            step: "gate".into(),
        })
    }
}

pub(super) mod tests_first_lifecycle {
    use super::super::{
        json, patch, Args, GatewayError, Git, Halt, Journal, Patch, Path, Result, Run, Step, Value,
    };

    pub(in crate::code_package) const INTERFACE_NAME: &str = "tests-first-interface.txt";
    #[allow(
        dead_code,
        reason = "the lifecycle interface defines the legacy refusal"
    )]
    pub(in crate::code_package) const LEGACY_REFUSAL: &str =
        "tests-first: legacy apply does not accept a tests-first run";

    pub(in crate::code_package) struct RedBinding {
        pub(in crate::code_package) ready: Value,
        pub(in crate::code_package) interface: String,
    }

    pub(super) fn activate(
        git: &Git,
        home: &Path,
        journal: &mut Journal,
        pending: &Value,
        args: &Args,
    ) -> Result<Value> {
        super::super::writer_dispatch::activate_tests_first(git, home, journal, pending, args)
    }

    pub(super) fn verify_ready(git: &Git, journal: &Journal, run: &Value) -> Result<()> {
        super::super::writer_dispatch::verify_tests_first_ready(git, journal, run)
    }

    pub(in crate::code_package) fn binding(journal: &Journal) -> Result<Option<RedBinding>> {
        let kinds = [
            "tests-first admitted",
            "tests-first execution intent",
            "tests-first prepared",
            "tests-first red intent",
            "tests-first red ready",
        ];
        let rows: Vec<_> = journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"]
                    .as_str()
                    .is_some_and(|kind| kinds.contains(&kind))
            })
            .collect();
        if rows.is_empty() {
            return Ok(None);
        }
        let inconsistent =
            || GatewayError("tests-first: red evidence is missing or inconsistent".into());
        if rows.len() != kinds.len()
            || rows
                .iter()
                .zip(kinds)
                .any(|(row, kind)| row["kind"] != kind)
            || rows[0]["pinSha256"] != rows[1]["pinSha256"]
            || rows[0]["pinSha256"] != rows[2]["pinSha256"]
        {
            return Err(inconsistent());
        }
        let pin_text = journal
            .read_verified("tests-first-pin.json", &rows[0]["pinSha256"])
            .map_err(|_| inconsistent())?;
        let receipt_text = journal
            .read_verified("tests-first-receipt.json", &rows[2]["receiptSha256"])
            .map_err(|_| inconsistent())?;
        let pin: Value = serde_json::from_str(&pin_text).map_err(|_| inconsistent())?;
        let receipt: Value = serde_json::from_str(&receipt_text).map_err(|_| inconsistent())?;
        let interface = receipt["interface"].as_str().ok_or_else(inconsistent)?;
        if receipt["status"] != "prepared"
            || receipt["pinSha256"] != rows[0]["pinSha256"]
            || receipt["interface"] != pin["manifest"]["interface"]["text"]
        {
            return Err(inconsistent());
        }
        Ok(Some(RedBinding {
            ready: (*rows[4]).clone(),
            interface: interface.to_string(),
        }))
    }

    pub(in crate::code_package) fn manifest(journal: &Journal) -> Result<Option<Value>> {
        if binding(journal)?.is_none() {
            return Ok(None);
        }
        let admitted = journal
            .events()
            .iter()
            .find(|event| event["kind"] == "tests-first admitted")
            .ok_or_else(|| {
                GatewayError("tests-first: red evidence is missing or inconsistent".into())
            })?;
        let text = journal.read_verified("tests-first-pin.json", &admitted["pinSha256"])?;
        let pin: Value = serde_json::from_str(&text).map_err(|_| {
            GatewayError("tests-first: red evidence is missing or inconsistent".into())
        })?;
        Ok(Some(pin["manifest"].clone()))
    }

    impl Run {
        pub(in crate::code_package) fn stop_tests_first_freeze<T>(
            &mut self,
            step: &str,
            reason: String,
        ) -> Step<T> {
            let attempt = self.attempt(step);
            let red = binding(&self.journal).and_then(|value| {
                value.ok_or_else(|| {
                    GatewayError("tests-first: red evidence is missing or inconsistent".into())
                })
            });
            let red = self.infra(step, red)?;
            let ready_seq = red.ready["seq"].clone();
            let rows: Vec<_> = self
                .journal
                .events()
                .iter()
                .filter(|row| {
                    row["kind"] == "tests-first freeze refused"
                        && row["step"] == step
                        && row["attempt"] == attempt
                })
                .cloned()
                .collect();
            if rows.len() > 1
                || rows.first().is_some_and(|row| {
                    row["red"] != self.seed
                        || row["readySeq"] != ready_seq
                        || row["reason"] != reason
                })
            {
                return self.infra(
                    step,
                    Err(GatewayError(
                        "tests-first: red evidence is missing or inconsistent".into(),
                    )),
                );
            }
            if rows.is_empty() {
                let recorded = self.journal.append(json!({
                    "kind": "tests-first freeze refused", "step": step,
                    "attempt": attempt, "red": self.seed, "readySeq": ready_seq, "reason": reason,
                }));
                self.infra(step, recorded)?;
            }
            self.out.remove("candidate");
            self.out
                .insert("stoppedAt".into(), json!("tests-first freeze"));
            self.out.insert("refused".into(), json!(reason));
            Err(Halt)
        }

        pub(in crate::code_package) fn check_tests_first_patch(
            &mut self,
            step: &str,
            patch: &Patch,
        ) -> Step<()> {
            self.check_tests_first_patch_impl(step, patch)
        }

        pub(in crate::code_package) fn check_tests_first_plan(
            &mut self,
            step: &str,
            plan: &patch::Plan,
        ) -> Step<()> {
            self.check_tests_first_plan_impl(step, plan)
        }

        pub(in crate::code_package) fn check_tests_first_writer_workspace(
            &mut self,
            step: &str,
            root: &Path,
        ) -> Step<()> {
            self.check_tests_first_writer_workspace_impl(step, root)
        }

        pub(in crate::code_package) fn guard_tests_first_candidate(
            &self,
            git: &Git,
            tree: &str,
        ) -> Result<()> {
            self.guard_tests_first_candidate_impl(git, tree)
        }

        pub(in crate::code_package) fn check_tests_first_tree(
            &mut self,
            step: &str,
            tree: Option<&str>,
        ) -> Step<()> {
            let pin = manifest(&self.journal);
            if self.infra(step, pin)?.is_none() {
                return Ok(());
            }
            let result = match tree {
                Some(tree) if !tree.is_empty() => self.guard_tests_first_candidate(&self.git, tree),
                _ => Err(GatewayError(
                    "tests-first: red evidence is missing or inconsistent".into(),
                )),
            };
            match result {
                Err(error)
                    if error.0.starts_with("tests-first: frozen path changed:")
                        || error
                            .0
                            .starts_with("tests-first: pinned registration changed:") =>
                {
                    self.stop_tests_first_freeze(step, error.0)
                }
                other => self.infra(step, other),
            }
        }

        pub(in crate::code_package) fn check_tests_first_commit(
            &mut self,
            step: &str,
            commit: Option<&str>,
            tree: &str,
        ) -> Step<()> {
            let pin = manifest(&self.journal);
            if self.infra(step, pin)?.is_none() {
                return Ok(());
            }
            self.check_tests_first_tree(step, Some(tree))?;
            if let Some(commit) = commit {
                let actual = self.git.rev(&format!("{commit}^{{tree}}"));
                let actual = self.infra(step, actual)?;
                if actual != tree {
                    return self.infra(
                        step,
                        Err(GatewayError(
                            "tests-first: commit tree does not match the checked tree".into(),
                        )),
                    );
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "launch_rerun_tests.rs"]
mod rerun_tests;

#[path = "starting_check.rs"]
pub(super) mod starting_check;

#[cfg(test)]
mod resume_scrubber_tests {
    use super::*;

    #[test]
    fn unbound_resume_uses_legacy_owner_selection() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("resume-screen-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = Config::new(Some(&root)).unwrap();
        cfg.home = root.clone();
        let git = Git::new(&root);
        let run = json!({});
        let resumed = resume_scrubber(&cfg, &git, &run).unwrap();
        let owner = Scrubber::for_owner_input(&cfg, &run).unwrap();
        assert_eq!(
            resumed.private("ordinary text"),
            owner.private("ordinary text")
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
