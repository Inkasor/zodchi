use super::review_repair_writer::{
    rr_writer_approved, rr_writer_receipt, RrWriterBinding, RrWriterReceipt,
};
use super::*;

// Resolve the expert against the reviewer already pinned for this run. This is
// the same candidate gate used at launch, including provider preflight.
pub(super) fn expert_pick(
    cfg: &Config,
    run: &Value,
    requested: Option<&str>,
) -> std::result::Result<Pick, String> {
    let args = args::parse(&run["inputs"]["args"])?;
    let mut table = models::table(cfg, Path::new(&args.repo), &args.models)?;
    let reviewer = &run["pair"][models::REVIEWER_ROLE];
    table.insert(
        models::REVIEWER_ROLE.into(),
        json!({ "candidates": [reviewer] }),
    );
    if let Some(requested) = requested {
        let parts: Vec<_> = requested.split_whitespace().collect();
        if parts.len() != 3 {
            return Err("model needs <provider> <model> <effort>".into());
        }
        if reviewer["provider"] == parts[0] && reviewer["model"] == parts[1] {
            return Err("the expert model is the same model as the reviewer".into());
        }
        table.insert(
            EXPERT_ROLE.into(),
            json!({ "candidates": [{
            "provider": parts[0], "model": parts[1], "effort": parts[2]
        }] }),
        );
    }
    let codex = if executor::flow_server(cfg).is_some() {
        Ok(())
    } else {
        models::local_codex_usable(cfg)
    };
    models::resolve(&table, &codex, EXPERT_ROLE, args.agent, &[]).map(|(writer, _, _)| writer)
}

pub(super) fn expert_rules(args: &Args) -> String {
    let mut rule = format!("\n\n{}", agent::NO_BUILD_RULE);
    if args.wave {
        rule.push(' ');
        rule.push_str(WAVE_WRITER_RULE);
    }
    RULES.replace("{{waveRules}}", &rule)
}

pub(super) fn agent_rules(wave: bool) -> String {
    if wave {
        AGENT_RULES.replace(
            agent::NO_BUILD_RULE,
            &format!("{} {WAVE_WRITER_RULE}", agent::NO_BUILD_RULE),
        )
    } else {
        AGENT_RULES.to_owned()
    }
}

pub(super) fn expert_preamble(
    template: &str,
    step: &str,
    id: &str,
    files: String,
    rules: &str,
    checks: &str,
    vars: Vec<(&str, String)>,
) -> String {
    let rules = format!("{rules}\n{checks}");
    let mut all = vec![
        ("step", step.to_string()),
        ("run", id.to_string()),
        ("files", files),
        ("rules", rules),
    ];
    all.extend(vars);
    render(template, &all)
}

pub(super) fn agent_boundary(files: &[String]) -> String {
    files
        .iter()
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn writer_turn_budget(pinned: bool, remaining: u32) -> String {
    if pinned {
        "This step has a pinned budget and no continuation turn limit.".to_string()
    } else {
        match remaining {
            0 => "This is the last allowed turn; no continuation turn follows.".to_string(),
            1 => "1 continuation turn remains after this one.".to_string(),
            count => format!("{count} continuation turns remain after this one."),
        }
    }
}

pub(super) fn agent_preamble(
    turn: &str,
    id: &str,
    boundary: &str,
    notes: &str,
    browser: &Value,
    args: &Args,
    plan: &verify::Plan,
) -> String {
    let checks = check_rules(args, plan);
    let rules = agent_rules(args.wave);
    let mut text = format!(
        "Step: {turn} (code-package v1, run {id})\n\n{rules}\nAllowed files:\n{boundary}\n\n{checks}\n\n{notes}"
    );
    if !plan.setup.is_empty() {
        text.push_str("\n\nThe engine completed the configured setup in this workspace.");
    }
    if let Some(variable) = browser["variable"].as_str() {
        text.push_str(&format!("\n\nThe pinned browser executable is available in the shell variable {variable}. Project tests choose headless mode."));
    }
    text
}

pub(super) fn writer_file_line(path: &str, blob: Option<&str>, note: &str) -> String {
    match blob {
        Some(blob) => format!("- {path}  blob {blob}{note}"),
        None => format!("- {path}  none (it does not exist)"),
    }
}

pub(super) fn writer_worktree_path(git: &Git, head: &str, path: &str) -> Result<PathBuf> {
    // On a checkout with core.symlinks=false, the file can look regular but actually hold a link's target.
    if !patch::no_links(&git.root, path) {
        return fail(format!(
            "{path}: a link or reparse point lies on its way, so it is not read"
        ));
    }
    if git.tracked_link(head, path)? {
        return fail(format!("{path}: Git keeps it as a link, so it is not read"));
    }
    Ok(git.root.join(path))
}

pub(super) fn activate_tests_first(
    git: &Git,
    home: &Path,
    journal: &mut Journal,
    pending: &Value,
    _args: &Args,
) -> Result<Value> {
    let ready = tests_first_red(git, home, journal, pending, true)?;
    let red = ready["commit"].as_str().ok_or_else(red_error)?;
    let mut run = pending.clone();
    run["base"] = json!(red);
    run["seed"] = json!(red);
    run["isolated"] = json!(true);
    run["inputs"]["args"]["base"] = json!(red);
    run["inputs"]["args"]["isolated"] = json!(true);
    let args = args::parse(&run["inputs"]["args"]).map_err(GatewayError)?;
    let paths = checks::ProjectPaths::new(home, git)?;
    let (policy, plan) = verify::levels::Policy::admit(git, red, red, &args, &paths)?
        .ok_or_else(|| GatewayError("tests-first: managed verification is required".into()))?;
    if !plan.setup.is_empty()
        || !plan.checks.is_empty()
        || !plan.verify.is_empty()
        || !plan.full_local.is_empty()
    {
        checks::preflight()?;
    }
    checks::preflight_tools(&plan.project().tools)?;
    run["verificationMode"] = json!(verify::levels::MODE);
    run["verificationPlan"] = plan.to_json();
    run["verificationPolicy"] = policy.pin();
    run["testsFirstReceipt"]["state"] = json!("ready");
    run["testsFirstReceipt"]["tree"] = ready["tree"].clone();
    run["testsFirstReceipt"]["commit"] = ready["commit"].clone();
    run["testsFirstReceipt"]["ref"] = ready["ref"].clone();
    run["testsFirstReceipt"]["policyBlob"] = ready["policyBlob"].clone();
    run["testsFirstReceipt"]["preparationSha256"] = ready["receiptSha256"].clone();
    let staging = journal.file(&format!(".run-{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    use std::io::Write;
    file.write_all(
        &serde_json::to_vec_pretty(&run).map_err(|error| GatewayError(error.to_string()))?,
    )?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&staging, journal.file("run.json"))?;
    let installed = journal.read_value("run.json").ok_or_else(red_error)?;
    if installed != run {
        return Err(red_error());
    }
    cut("tests-first activated");
    Ok(run)
}

pub(super) fn verify_tests_first_ready(git: &Git, journal: &Journal, run: &Value) -> Result<()> {
    let home = Config::new(None)?.home;
    let id = run["runId"].as_str().ok_or_else(red_error)?;
    let (mut copy, _) = Journal::open(&home, id)?;
    copy.load_for_shutdown()?;
    let ready = tests_first_red(git, &home, &mut copy, run, false)?;
    let marker = &run["testsFirstReceipt"];
    if marker["state"] != "ready"
        || run["base"] != ready["commit"]
        || run["seed"] != ready["commit"]
        || marker["tree"] != ready["tree"]
        || marker["commit"] != ready["commit"]
        || marker["ref"] != ready["ref"]
        || marker["policyBlob"] != ready["policyBlob"]
        || marker["preparationSha256"] != ready["receiptSha256"]
        || super::launch::tests_first_lifecycle::binding(journal)?.is_none()
    {
        return Err(red_error());
    }
    let args = args::parse(&run["inputs"]["args"]).map_err(GatewayError)?;
    let paths = checks::ProjectPaths::new(&home, git)?;
    let red = run["base"].as_str().ok_or_else(red_error)?;
    verify::levels::Policy::from_run(git, red, red, run, &args, &paths)?.ok_or_else(red_error)?;
    Ok(())
}

pub(super) fn ordinary_mode(root: &Path, path: &str, expected: &str) -> Result<bool> {
    let metadata = match std::fs::symlink_metadata(root.join(path)) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_file()
        || !args::preparation_ordinary_metadata(&metadata)
        || !patch::no_links(root, path)
    {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let executable = metadata.permissions().mode() & 0o111 != 0;
        Ok(executable == (expected == "100755"))
    }
    #[cfg(not(unix))]
    {
        Ok(matches!(expected, "100644" | "100755"))
    }
}

pub(super) fn workspace_bytes(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    match std::fs::read(root.join(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

pub(super) fn workspace_alias(root: &Path, path: &str) -> Result<bool> {
    let mut directory = root.to_path_buf();
    for part in path.split('/') {
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        };
        let folded = part.to_lowercase();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if name != part && name.to_lowercase() == folded {
                return Ok(true);
            }
        }
        directory.push(part);
        match std::fs::symlink_metadata(&directory) {
            Ok(metadata) if !args::preparation_ordinary_metadata(&metadata) => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

fn skip_rust_text(text: &str, start: usize) -> std::result::Result<Option<usize>, ()> {
    let bytes = text.as_bytes();
    if bytes.get(start..start + 2) == Some(b"//") {
        return Ok(Some(
            start
                + bytes[start..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .unwrap_or(bytes.len() - start),
        ));
    }
    if bytes.get(start..start + 2) == Some(b"/*") {
        let (mut depth, mut index) = (1usize, start + 2);
        while index < bytes.len() {
            if bytes.get(index..index + 2) == Some(b"/*") {
                depth += 1;
                index += 2;
            } else if bytes.get(index..index + 2) == Some(b"*/") {
                depth -= 1;
                index += 2;
                if depth == 0 {
                    return Ok(Some(index));
                }
            } else {
                index += 1;
            }
        }
        return Err(());
    }
    let raw = if bytes.get(start) == Some(&b'r') {
        Some(start + 1)
    } else if matches!(bytes.get(start), Some(b'b' | b'c')) && bytes.get(start + 1) == Some(&b'r') {
        Some(start + 2)
    } else {
        None
    };
    if let Some(mut end) = raw {
        let hashes_start = end;
        while bytes.get(end) == Some(&b'#') {
            end += 1;
        }
        if bytes.get(end) == Some(&b'"') {
            let hashes = end - hashes_start;
            end += 1;
            while end < bytes.len() {
                if bytes[end] == b'"'
                    && bytes
                        .get(end + 1..end + 1 + hashes)
                        .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#'))
                {
                    return Ok(Some(end + 1 + hashes));
                }
                end += 1;
            }
            return Err(());
        }
    }
    if bytes.get(start) == Some(&b'"') {
        let mut index = start + 1;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index += 2,
                b'"' => return Ok(Some(index + 1)),
                _ => index += 1,
            }
        }
        return Err(());
    }
    if bytes.get(start) == Some(&b'\'') {
        let tail = text.get(start + 1..).ok_or(())?;
        if let Some(ch) = tail.chars().next() {
            let end = start + 1 + ch.len_utf8();
            if bytes.get(end) == Some(&b'\'') {
                return Ok(Some(end + 1));
            }
            if ch == '\\' {
                let mut index = end + 1;
                while index < bytes.len() && bytes[index] != b'\n' {
                    if bytes[index] == b'\'' {
                        return Ok(Some(index + 1));
                    }
                    index += 1;
                }
                return Err(());
            }
        }
    }
    Ok(None)
}

fn rust_trivia(text: &str, mut index: usize) -> std::result::Result<usize, ()> {
    let bytes = text.as_bytes();
    while index < bytes.len() {
        if bytes[index].is_ascii_whitespace() {
            index += 1;
        } else if bytes.get(index..index + 2) == Some(b"//")
            || bytes.get(index..index + 2) == Some(b"/*")
        {
            index = skip_rust_text(text, index)?.ok_or(())?;
        } else {
            break;
        }
    }
    Ok(index)
}

pub(super) fn inner_attributes(text: &str) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let mut attributes = Vec::new();
    let mut stack = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if let Some(next) = skip_rust_text(text, index).ok()? {
            index = next;
            continue;
        }
        if stack.is_empty() && bytes[index] == b'#' {
            let bang = rust_trivia(text, index + 1).ok()?;
            if bytes.get(bang) == Some(&b'!') {
                let opening = rust_trivia(text, bang + 1).ok()?;
                if bytes.get(opening) == Some(&b'[') {
                    let mut nested = 1usize;
                    let mut end = opening + 1;
                    while end < bytes.len() && nested > 0 {
                        if let Some(next) = skip_rust_text(text, end).ok()? {
                            end = next;
                        } else {
                            match bytes[end] {
                                b'[' => nested += 1,
                                b']' => nested -= 1,
                                _ => {}
                            }
                            end += 1;
                        }
                    }
                    if nested != 0 {
                        return None;
                    }
                    attributes.push(text.get(index..end)?.to_string());
                    index = end;
                    continue;
                }
            }
        }
        match bytes[index] {
            b'{' => stack.push(b'}'),
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'}' | b')' | b']' if stack.pop() != Some(bytes[index]) => return None,
            _ => {}
        }
        index += 1;
    }
    stack.is_empty().then_some(attributes)
}

pub(super) fn red_error() -> GatewayError {
    GatewayError("tests-first: red evidence is missing or inconsistent".into())
}

fn red_output(
    git: &Git,
    args: &[&str],
    index: Option<&Path>,
    input: Option<&[u8]>,
) -> Result<std::process::Output> {
    let mut env = vec![
        ("GIT_NO_REPLACE_OBJECTS", "1".into()),
        ("GIT_NO_LAZY_FETCH", "1".into()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "".into()),
        ("GIT_NAMESPACE", "".into()),
        ("GIT_CONFIG_COUNT", "0".into()),
        ("GIT_CONFIG_PARAMETERS", "".into()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_CONFIG_SYSTEM", "/dev/null".into()),
    ];
    if let Some(index) = index {
        env.push(("GIT_INDEX_FILE", index.as_os_str().to_owned()));
    }
    git.output(args, &env, input).map_err(|_| red_error())
}

fn red_git(
    git: &Git,
    args: &[&str],
    index: Option<&Path>,
    input: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let output = red_output(git, args, index, input)?;
    if !output.status.success() {
        return Err(red_error());
    }
    Ok(output.stdout)
}

pub(super) fn red_entry(
    git: &Git,
    tree: &str,
    path: &str,
) -> Result<Option<(String, String, String)>> {
    let bytes = red_git(
        git,
        &["--no-replace-objects", "ls-tree", "-z", tree, "--", path],
        None,
        None,
    )?;
    let mut found = None;
    for row in bytes.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
        let row = std::str::from_utf8(row).map_err(|_| red_error())?;
        let (metadata, name) = row.split_once('\t').ok_or_else(red_error)?;
        if name == path {
            let fields: Vec<_> = metadata.split(' ').collect();
            if fields.len() != 3 || found.is_some() {
                return Err(red_error());
            }
            found = Some((
                fields[0].to_string(),
                fields[1].to_string(),
                fields[2].to_string(),
            ));
        }
    }
    Ok(found)
}

pub(super) fn red_blob(git: &Git, tree: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let Some((mode, kind, oid)) = red_entry(git, tree, path)? else {
        return Ok(None);
    };
    if kind != "blob" || !matches!(mode.as_str(), "100644" | "100755") {
        return Err(red_error());
    }
    Ok(Some(red_git(
        git,
        &["--no-replace-objects", "cat-file", "blob", &oid],
        None,
        None,
    )?))
}

pub(super) fn red_paths(git: &Git, tree: &str) -> Result<Vec<String>> {
    let output = red_git(
        git,
        &["--no-replace-objects", "ls-tree", "-r", "-z", tree],
        None,
        None,
    )?;
    let mut paths = Vec::new();
    for row in output
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let separator = row
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or_else(red_error)?;
        if let Ok(path) = std::str::from_utf8(&row[separator + 1..]) {
            paths.push(path.to_string());
        }
    }
    Ok(paths)
}

fn red_text(
    git: &Git,
    args: &[&str],
    index: Option<&Path>,
    input: Option<&[u8]>,
) -> Result<String> {
    let bytes = red_git(git, args, index, input)?;
    let text = String::from_utf8(bytes).map_err(|_| red_error())?;
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn red_value(journal: &Journal, name: &str, digest: &Value) -> Result<Value> {
    let metadata = std::fs::symlink_metadata(journal.file(name)).map_err(|_| red_error())?;
    if !metadata.is_file() || !args::preparation_ordinary_metadata(&metadata) {
        return Err(red_error());
    }
    let text = journal
        .read_verified(name, digest)
        .map_err(|_| red_error())?;
    serde_json::from_str(&text).map_err(|_| red_error())
}

fn red_ref(git: &Git, reference: &str) -> Result<Option<String>> {
    let symbolic = red_output(git, &["symbolic-ref", "-q", reference], None, None)?;
    match symbolic.status.code() {
        Some(0) => return fail("tests-first: red ref conflicts with its intent"),
        Some(1) => {}
        _ => return Err(red_error()),
    }
    let output = red_output(
        git,
        &["show-ref", "--verify", "--quiet", reference],
        None,
        None,
    )?;
    match output.status.code() {
        Some(0) => Ok(Some(red_text(
            git,
            &["show-ref", "--verify", "--hash", reference],
            None,
            None,
        )?)),
        Some(1) => {
            let path = red_text(git, &["rev-parse", "--git-path", reference], None, None)?;
            let path = Path::new(&path);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                git.root.join(path)
            };
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err(red_error()),
            }
        }
        _ => Err(red_error()),
    }
}

fn red_identity(line: &str) -> bool {
    let Some((name, tail)) = line.rsplit_once('>') else {
        return false;
    };
    let Some((name, address)) = name.split_once('<') else {
        return false;
    };
    let fields: Vec<_> = tail.split_whitespace().collect();
    !name.trim().is_empty()
        && !address.is_empty()
        && !line.chars().any(char::is_control)
        && fields.len() == 2
        && fields[0].bytes().all(|byte| byte.is_ascii_digit())
        && fields[1].len() == 5
        && matches!(fields[1].as_bytes()[0], b'+' | b'-')
        && fields[1].as_bytes()[1..].iter().all(u8::is_ascii_digit)
}

fn red_ident(git: &Git, variable: &str) -> Result<String> {
    let env = [
        ("GIT_NO_REPLACE_OBJECTS", "1".into()),
        ("GIT_NO_LAZY_FETCH", "1".into()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "".into()),
        ("GIT_NAMESPACE", "".into()),
    ];
    let output = git.output(&["var", variable], &env, None)?;
    if !output.status.success() {
        return Err(red_error());
    }
    let text = String::from_utf8(output.stdout).map_err(|_| red_error())?;
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn red_projection(
    git: &Git,
    parent: &str,
    tree: &str,
    changes: &Map<String, Value>,
    pin: &Value,
) -> Result<Value> {
    for (path, image) in changes {
        let entry = red_entry(git, tree, path)?.ok_or_else(red_error)?;
        if entry.1 != "blob" || image["mode"] != entry.0 || image["blob"] != entry.2 {
            return Err(red_error());
        }
    }
    let diff = red_git(
        git,
        &[
            "--no-replace-objects",
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-r",
            "-z",
            parent,
            tree,
        ],
        None,
        None,
    )?;
    for path in diff
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = std::str::from_utf8(path).map_err(|_| red_error())?;
        if !changes.contains_key(path) {
            return Err(red_error());
        }
    }
    for host in inline_hosts(&pin["manifest"]) {
        let path = host["path"].as_str().ok_or_else(red_error)?;
        let original = red_blob(git, parent, path)?.ok_or_else(red_error)?;
        let updated = red_blob(git, tree, path)?.ok_or_else(red_error)?;
        let original = std::str::from_utf8(&original).map_err(|_| red_error())?;
        let updated = std::str::from_utf8(&updated).map_err(|_| red_error())?;
        if !host_valid(&pin["manifest"], path, updated, original) {
            return Err(red_error());
        }
    }
    let mut frozen = Map::new();
    for path in frozen_paths(&pin["manifest"]) {
        let (mode, kind, blob) = red_entry(git, tree, &path)?.ok_or_else(red_error)?;
        if kind != "blob" || !matches!(mode.as_str(), "100644" | "100755") {
            return Err(red_error());
        }
        frozen.insert(path, json!({"mode": mode, "kind": kind, "blob": blob}));
    }
    Ok(json!({"frozen": frozen, "registrations": pin["manifest"]["registrations"]}))
}

pub(super) fn tests_first_red(
    git: &Git,
    home: &Path,
    journal: &mut Journal,
    run: &Value,
    effects: bool,
) -> Result<Value> {
    let marker = &run["testsFirstReceipt"];
    let parent = marker["parent"].as_str().ok_or_else(red_error)?;
    if !matches!(parent.len(), 40 | 64)
        || !parent
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(red_error());
    }
    let raw = &marker["preparationInput"];
    let artifacts = marker["artifacts"]
        .as_str()
        .map(Path::new)
        .ok_or_else(red_error)?;
    let brief = raw["brief"].as_str().map(Path::new).ok_or_else(red_error)?;
    let expected_artifacts = brief.parent().ok_or_else(red_error)?.join("artifacts");
    if marker["version"] != 1
        || run["isolated"] != true
        || !raw["repo"]
            .as_str()
            .zip(run["repo"].as_str())
            .is_some_and(|(input, saved)| Path::new(input) == Path::new(saved))
        || raw["brief"] != run["inputs"]["brief"]
        || raw["isolated"] != true
        || !brief.is_absolute()
        || !artifacts.is_absolute()
        || artifacts != expected_artifacts.as_path()
    {
        return Err(red_error());
    }
    let mut effective = raw.clone();
    effective
        .as_object_mut()
        .ok_or_else(red_error)?
        .remove("testsFirst");
    if marker["state"] == "ready" {
        effective["base"] = marker["commit"].clone();
    }
    if effective != run["inputs"]["args"] {
        return Err(red_error());
    }
    let mut bootstrap = run.clone();
    let object = bootstrap.as_object_mut().ok_or_else(red_error)?;
    for field in [
        "base",
        "seed",
        "verificationMode",
        "verificationPlan",
        "verificationPolicy",
    ] {
        object.remove(field);
    }
    bootstrap["inputs"]["args"] = raw.clone();
    bootstrap["inputs"]["args"]
        .as_object_mut()
        .ok_or_else(red_error)?
        .remove("testsFirst");
    bootstrap["testsFirstReceipt"]["state"] = json!("pending");
    let saved_marker = bootstrap["testsFirstReceipt"]
        .as_object_mut()
        .ok_or_else(red_error)?;
    for field in ["tree", "commit", "ref", "policyBlob", "preparationSha256"] {
        saved_marker.remove(field);
    }
    let bootstrap_digest = sha256_hex(bootstrap.to_string());
    let prepared_before = journal
        .events()
        .iter()
        .any(|event| event["kind"] == "tests-first prepared");
    if !prepared_before {
        if journal.events().iter().any(|event| {
            matches!(
                event["kind"].as_str(),
                Some("tests-first red intent" | "tests-first red ready")
            )
        }) {
            return Err(red_error());
        }
        if !effects {
            return Err(red_error());
        }
        let request = tests_first::Preparation {
            raw,
            git,
            parent,
            artifacts,
            home,
        };
        tests_first::prepare(&request, journal)?;
        cut("tests-first prepared");
    }
    let kinds = [
        "tests-first admitted",
        "tests-first execution intent",
        "tests-first prepared",
        "tests-first red intent",
        "tests-first red ready",
    ];
    let rows: Vec<Value> = journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"]
                .as_str()
                .is_some_and(|kind| kinds.contains(&kind))
        })
        .cloned()
        .collect();
    if rows.len() < 3
        || rows.len() > kinds.len()
        || rows
            .iter()
            .zip(kinds)
            .any(|(row, kind)| row["kind"] != kind)
        || rows[0]["pinSha256"] != rows[1]["pinSha256"]
        || rows[0]["pinSha256"] != rows[2]["pinSha256"]
        || rows[0].get("receiptSha256").is_some()
        || rows[1].get("receiptSha256").is_some()
    {
        return Err(red_error());
    }
    let pin = red_value(journal, "tests-first-pin.json", &rows[0]["pinSha256"])?;
    let receipt = red_value(
        journal,
        "tests-first-receipt.json",
        &rows[2]["receiptSha256"],
    )?;
    let input_digest = args_digest(raw);
    let parent_tree = red_text(
        git,
        &[
            "--no-replace-objects",
            "rev-parse",
            &format!("{parent}^{{tree}}"),
        ],
        None,
        None,
    )?;
    let policy = red_entry(git, parent, verify::CONFIG)?.ok_or_else(red_error)?;
    if policy.1 != "blob" || !matches!(policy.0.as_str(), "100644" | "100755") {
        return Err(red_error());
    }
    if pin["version"] != 1
        || pin["parent"] != parent
        || pin["parentTree"] != parent_tree
        || marker["parentTree"] != parent_tree
        || pin["argsSha256"] != input_digest
        || receipt["argsSha256"] != input_digest
        || pin["manifest"] != raw["testsFirst"]
        || receipt["status"] != "prepared"
        || receipt["parent"] != parent
        || receipt["parentTree"] != parent_tree
        || receipt["pinSha256"] != rows[0]["pinSha256"]
        || pin["policyBlob"] != policy.2
        || receipt["policyBlob"] != policy.2
        || receipt["interface"] != pin["manifest"]["interface"]["text"]
        || !receipt["checks"].as_array().is_some_and(|checks| {
            let static_rows: Vec<_> = checks
                .iter()
                .filter(|check| check["role"] == "static")
                .collect();
            static_rows.len() == 1 && static_rows[0]["inputTree"] == receipt["tree"]
        })
    {
        return Err(red_error());
    }
    let changes = receipt["changes"].as_object().ok_or_else(red_error)?;
    let mut expected = std::collections::BTreeSet::new();
    for item in pin["manifest"]["frozen"].as_array().ok_or_else(red_error)? {
        expected.insert(item["path"].as_str().ok_or_else(red_error)?.to_string());
    }
    for item in pin["manifest"]["registrations"]
        .as_array()
        .ok_or_else(red_error)?
    {
        expected.insert(item["path"].as_str().ok_or_else(red_error)?.to_string());
    }
    if expected
        != changes
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    {
        return Err(red_error());
    }
    for (path, image) in changes {
        if !image.as_object().is_some_and(|object| {
            object.len() == 4
                && ["prior", "blob", "mode", "text"]
                    .iter()
                    .all(|key| object.contains_key(*key))
        }) {
            return Err(red_error());
        }
        let prior = red_entry(git, parent, path)?;
        let previous = prior.as_ref().map_or("absent", |entry| entry.2.as_str());
        let mode = prior.as_ref().map_or("100644", |entry| entry.0.as_str());
        let text = image["text"].as_str().ok_or_else(red_error)?;
        let hash = red_text(
            git,
            &["hash-object", "--no-filters", "--stdin"],
            None,
            Some(text.as_bytes()),
        )?;
        if image["prior"] != previous
            || image["mode"] != mode
            || image["blob"] != hash
            || !matches!(mode, "100644" | "100755")
            || prior.as_ref().is_some_and(|entry| entry.1 != "blob")
        {
            return Err(red_error());
        }
    }
    let id = run["runId"].as_str().ok_or_else(red_error)?;
    if journal.dir.file_name().and_then(|name| name.to_str()) != Some(id) {
        return Err(red_error());
    }
    let tree = receipt["tree"].as_str().ok_or_else(red_error)?;
    let reference = format!("refs/zodchi/tests-first/{id}/red");
    let intent = if let Some(intent) = rows.get(3) {
        intent.clone()
    } else {
        if !effects {
            return Err(red_error());
        }
        let author = red_ident(git, "GIT_AUTHOR_IDENT")?;
        let committer = red_ident(git, "GIT_COMMITTER_IDENT")?;
        if !red_identity(&author) || !red_identity(&committer) {
            return Err(red_error());
        }
        let payload = format!(
            "tree {tree}\nparent {parent}\nauthor {author}\ncommitter {committer}\n\nzodchi tests-first red {id}\n"
        );
        let oid = red_text(
            git,
            &["hash-object", "-t", "commit", "--stdin"],
            None,
            Some(payload.as_bytes()),
        )?;
        let intent = json!({"kind": "tests-first red intent", "runId": id, "receiptSha256": rows[2]["receiptSha256"], "bootstrapSha256": bootstrap_digest, "parent": parent, "tree": tree, "ref": reference, "payload": payload, "commit": oid});
        journal.append(intent)?;
        cut("tests-first red intent");
        journal.events().last().cloned().ok_or_else(red_error)?
    };
    let payload = intent["payload"].as_str().ok_or_else(red_error)?;
    let oid = intent["commit"].as_str().ok_or_else(red_error)?;
    if oid.len() != parent.len()
        || !oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(red_error());
    }
    let lines: Vec<_> = payload.lines().collect();
    if lines.len() != 6
        || lines[0] != format!("tree {tree}")
        || lines[1] != format!("parent {parent}")
        || !lines[2].strip_prefix("author ").is_some_and(red_identity)
        || !lines[3]
            .strip_prefix("committer ")
            .is_some_and(red_identity)
        || !lines[4].is_empty()
        || lines[5] != format!("zodchi tests-first red {id}")
        || !payload.ends_with('\n')
    {
        return Err(red_error());
    }
    if intent["runId"] != id
        || intent["receiptSha256"] != rows[2]["receiptSha256"]
        || intent["bootstrapSha256"] != bootstrap_digest
        || intent["parent"] != parent
        || intent["tree"] != tree
        || intent["ref"] != reference
        || red_text(
            git,
            &["hash-object", "-t", "commit", "--stdin"],
            None,
            Some(payload.as_bytes()),
        )? != oid
    {
        return Err(red_error());
    }
    let ready_exists = rows.len() == 5;
    let current_ref =
        red_ref(git, &reference).map_err(|error| if ready_exists { red_error() } else { error })?;
    if current_ref.as_deref().is_some_and(|value| value != oid) {
        return if ready_exists {
            Err(red_error())
        } else {
            fail("tests-first: red ref conflicts with its intent")
        };
    }
    if ready_exists && current_ref.is_none() {
        return Err(red_error());
    }
    if !ready_exists && effects && current_ref.is_none() {
        let mut attempt = 0u64;
        let index = loop {
            let directory =
                journal.file(&format!("tests-first-red-{}-{attempt}", std::process::id()));
            match std::fs::create_dir(&directory) {
                Ok(()) => break directory.join("index"),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    attempt = attempt.checked_add(1).ok_or_else(red_error)?;
                }
                Err(_) => return Err(red_error()),
            }
        };
        red_git(git, &["read-tree", parent], Some(&index), None)?;
        for (path, image) in changes {
            let text = image["text"].as_str().ok_or_else(red_error)?;
            let blob = red_text(
                git,
                &["hash-object", "-w", "--no-filters", "--stdin"],
                None,
                Some(text.as_bytes()),
            )?;
            if image["blob"] != blob {
                return Err(red_error());
            }
            red_git(
                git,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    image["mode"].as_str().ok_or_else(red_error)?,
                    &blob,
                    path,
                ],
                Some(&index),
                None,
            )?;
        }
        if red_text(git, &["write-tree"], Some(&index), None)? != tree {
            return Err(red_error());
        }
        red_projection(git, parent, tree, changes, &pin)?;
        let exists = red_output(
            git,
            &["--no-replace-objects", "cat-file", "-e", oid],
            None,
            None,
        )?
        .status
        .success();
        if exists {
            if red_git(
                git,
                &["--no-replace-objects", "cat-file", "commit", oid],
                None,
                None,
            )? != payload.as_bytes()
            {
                return Err(red_error());
            }
        } else {
            if red_text(
                git,
                &["hash-object", "-w", "-t", "commit", "--stdin"],
                None,
                Some(payload.as_bytes()),
            )? != oid
            {
                return Err(red_error());
            }
            cut("tests-first red object");
        }
        let zero = "0".repeat(oid.len());
        let update = red_output(
            git,
            &["update-ref", "--no-deref", &reference, oid, &zero],
            None,
            None,
        )?;
        if !update.status.success() && red_ref(git, &reference)?.as_deref() != Some(oid) {
            return fail("tests-first: red ref conflicts with its intent");
        }
        if update.status.success() {
            cut("tests-first red ref");
        }
    }
    if red_ref(git, &reference)?.as_deref() != Some(oid)
        || red_git(
            git,
            &["--no-replace-objects", "cat-file", "commit", oid],
            None,
            None,
        )? != payload.as_bytes()
        || red_text(
            git,
            &[
                "--no-replace-objects",
                "rev-parse",
                &format!("{oid}^{{tree}}"),
            ],
            None,
            None,
        )? != tree
    {
        return Err(red_error());
    }
    let projection = red_projection(git, parent, tree, changes, &pin)?;
    let red_policy = red_entry(git, oid, verify::CONFIG)?
        .ok_or_else(red_error)?
        .2;
    let ready = if ready_exists {
        let ready = rows[4].clone();
        if ready["intentSeq"] != intent["seq"]
            || ready["receiptSha256"] != rows[2]["receiptSha256"]
            || ready["parent"] != parent
            || ready["commit"] != oid
            || ready["tree"] != tree
            || ready["ref"] != reference
            || ready["policyBlob"] != red_policy
            || ready["projection"] != projection
        {
            return Err(red_error());
        }
        ready
    } else {
        if !effects {
            return Err(red_error());
        }
        let ready = json!({"kind": "tests-first red ready", "intentSeq": intent["seq"], "receiptSha256": rows[2]["receiptSha256"], "parent": parent, "commit": oid, "tree": tree, "ref": reference, "policyBlob": red_policy, "projection": projection});
        journal.append(ready)?;
        cut("tests-first red ready");
        journal.events().last().cloned().ok_or_else(red_error)?
    };
    Ok(ready)
}

impl Run {
    pub(super) fn stop_blocked<T>(&mut self, step: &str, round: u32, patch: &Patch) -> Step<T> {
        self.out.insert(
            "stoppedAt".into(),
            json!(if step == "write" {
                "write".to_string()
            } else {
                step.split(' ').next().unwrap_or(step).to_string()
            }),
        );
        let q = if patch.questions.is_empty() {
            patch.summary.clone()
        } else {
            patch.questions.join(" | ")
        };
        self.out.insert("question".into(), json!(q));
        if self.args.agent {
            let checks = self
                .journal
                .events()
                .iter()
                .filter(|event| {
                    event["kind"] == "done"
                        && event["step"] == self.step
                        && event["attempt"].as_u64() == Some(u64::from(self.attempt(&self.step)))
                })
                .flat_map(|event| event["result"]["checks"].as_array().into_iter().flatten())
                .filter(|check| check["exitCode"].as_i64().is_some_and(|code| code != 0));
            for check in checks {
                let result = check["result"].as_str().unwrap_or("");
                let hint = if result.contains("ERR_MODULE_NOT_FOUND") {
                    Some(
                        "A recorded writer check reported ERR_MODULE_NOT_FOUND. Install the project's Node dependencies using its configured setup, then reply to the blocked writer before resuming, or use the candidate acceptance runner.",
                    )
                } else if result.lines().any(|line| {
                    line.split_once("browserType.launch:")
                        .is_some_and(|(_, diagnostic)| {
                            diagnostic
                                .trim_start()
                                .starts_with("Executable doesn't exist at ")
                        })
                }) {
                    Some(
                        "A recorded writer check reports a missing browser executable. Restore the configured executable, then reply to the blocked writer before resuming, or use the candidate acceptance runner.",
                    )
                } else {
                    None
                };
                if let Some(hint) = hint {
                    self.out.insert("prerequisiteHint".into(), json!(hint));
                    break;
                }
            }
        }
        self.out.insert("status".into(), json!("waiting"));
        self.keep_claim = true;
        let waiting_step = if self.args.agent {
            self.step.clone()
        } else {
            step.to_string()
        };
        let step = waiting_step.as_str();
        let attempt = self.attempt(step);
        if self.journal.last("waiting", step, attempt).is_none() {
            let event = self.journal.append(json!({
                "kind": "waiting", "step": step, "round": round, "attempt": attempt,
                "question": q, "questionCount": patch.questions.len(),
            }));
            self.infra(step, event)?;
        }
        Err(Halt)
    }

    pub(super) fn record_saved_write(
        &mut self,
        turn: &str,
        round: u32,
        mut handle: Value,
        workspace_digest: Option<String>,
    ) -> Step<()> {
        let attempt = self.attempt(turn);
        if self.journal.last("writer saved", turn, attempt).is_some() {
            return Ok(());
        }
        let receipt = self
            .journal
            .last("done", turn, attempt)
            .expect("saved write has a writer result");
        handle["runId"] = json!(self.id);
        handle["step"] = json!(turn);
        handle["attempt"] = json!(attempt);
        handle["round"] = json!(round);
        handle["resultSeq"] = receipt["seq"].clone();
        let recorded = self.journal.append(json!({
            "kind": "writer saved", "step": turn, "round": round, "attempt": attempt,
            "savedWrite": handle, "workspaceDigest": workspace_digest,
        }));
        self.infra(turn, recorded)
    }

    /// One writer turn: the prompt from its template, the brief, the claimed files and `extra` attachments; the
    /// answer is a patch by this version's schema.
    pub(super) fn writer_turn(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
    ) -> Step<Patch> {
        self.writer_turn_inner(step, round, template, vars, extra, failed_tree, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn writer_turn_inner(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
        expert: Option<&Value>,
    ) -> Step<Patch> {
        self.writer_turn_with_repair(
            step,
            round,
            template,
            vars,
            extra,
            failed_tree,
            expert,
            None,
        )
        .map(|(patch, _)| patch)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn writer_turn_with_repair(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        mut extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
        expert: Option<&Value>,
        repair: Option<&RrWriterBinding<'_>>,
    ) -> Step<(Patch, Option<RrWriterReceipt>)> {
        self.step = step.to_string();
        if matches!(step, "write" | "expert round") && self.history.is_object() {
            extra.push((
                "previous-package.json".into(),
                self.history.to_string().into_bytes(),
            ));
        }
        let binding = super::launch::tests_first_lifecycle::binding(&self.journal);
        if let Some(binding) = self.infra(step, binding)? {
            extra.push((
                super::launch::tests_first_lifecycle::INTERFACE_NAME.into(),
                binding.interface.into_bytes(),
            ));
        }
        if self.args.agent && expert.is_none() && !step.starts_with("privacy revise ") {
            extra.retain(|(name, _)| name != "starting-check-failure.txt");
            return if repair.is_some() {
                self.agent_turn_inner(step, round, vars, extra, repair)
            } else {
                self.agent_turn(step, round, vars, extra)
                    .map(|patch| (patch, None))
            };
        }
        // A recorded answer or request is replayed or polled before anything is read from the live work tree.
        let attempt = self.attempt(step);
        let recorded =
            self.done(step).is_some() || !self.journal.all("intent", step, attempt).is_empty();
        let built = if recorded {
            Ok(ScreenedPrompt::Prompt(String::new()))
        } else {
            (|| -> Result<ScreenedPrompt> {
                let scrubber = Scrubber::new(&self.cfg)?;
                let places = self.private_places();
                let writer_files = if let Some(binding) = repair {
                    let mut paths: Vec<_> = binding.claimed.keys().cloned().collect();
                    paths.extend(rr_writer_approved(&self.journal, binding)?);
                    paths
                } else {
                    self.writer_files(round)
                };
                let (files, attached, mut omissions) = if let Some(binding) = repair {
                    let mut lines = Vec::new();
                    let mut attached = Vec::new();
                    let mut omissions = Vec::new();
                    for (index, path) in writer_files.iter().enumerate() {
                        if let Some((_, reason)) = scrubber.input_withholdings(path).next() {
                            omissions.push(format!(
                                "claimed file #{} (file name, {})",
                                index + 1,
                                reason.reason()
                            ));
                            continue;
                        }
                        let Some((mode, kind, id)) = self.git.entry_at(binding.tree, path)? else {
                            lines.push(writer_file_line(path, None, ""));
                            continue;
                        };
                        if (mode != "100644" && mode != "100755") || kind != "blob" {
                            return fail("Invalid repair writer tree entry.");
                        }
                        let bytes = self.git.show(binding.tree, path)?.ok_or_else(|| {
                            GatewayError("Missing repair writer tree blob.".into())
                        })?;
                        let withheld = if bytes.contains(&0) {
                            Vec::new()
                        } else {
                            withheld_input_lines(&scrubber, &bytes, &self.allowed_input_digests)
                        };
                        let (bytes, note) = if withheld.is_empty() {
                            (bytes, "")
                        } else {
                            let preview = if self.step.starts_with("privacy revise ") {
                                privacy_preview(&self.id, path, &bytes, &withheld)?
                            } else {
                                Scrubber::redact_lines(&String::from_utf8_lossy(&bytes), &withheld)
                                    .into_bytes()
                            };
                            (
                                preview,
                                " (screened preview. Use only visible text in exact old fragments. \
                            Give complete replacement content to remove or replace withheld lines.)",
                            )
                        };
                        lines.push(writer_file_line(path, Some(&id), note));
                        attached.push((path.clone(), bytes));
                    }
                    (lines.join("\n"), attached, omissions)
                } else {
                    self.files_view(&scrubber, failed_tree, &writer_files)?
                };
                omissions.extend(self.withheld_brief(&scrubber));
                if !omissions.is_empty() {
                    return Ok(ScreenedPrompt::Withheld(omissions));
                }
                let mut check_text = check_rules(&self.args, &self.verify_plan);
                if expert.is_some() {
                    check_text = check_text.replace("the brief may say what they are; the engine does not pass their command lines", "screened command descriptions may appear in the failure history");
                }
                let text = expert_preamble(
                    template,
                    step,
                    &self.id,
                    files,
                    &expert_rules(&self.args),
                    &check_text,
                    vars,
                );
                let brief = input_attachment(&self.brief, &places);
                let mut attachments = vec![("brief".to_string(), brief)];
                attachments.extend(extra);
                attachments.extend(attached);
                compose_prompt(&text, &attachments).map(ScreenedPrompt::Prompt)
            })()
        };
        let prompt = match built {
            Ok(ScreenedPrompt::Prompt(prompt)) => prompt,
            Ok(ScreenedPrompt::Withheld(locations)) => {
                return self.stop_screening(
                    step,
                    "The brief or claimed working files contain material that would be withheld",
                    &locations,
                );
            }
            Err(e) => {
                if repair.is_some() {
                    return self.rr_writer_evidence(step, Err(e));
                }
                // A binary claimed file cannot be shown to the expert.
                self.out
                    .insert("stoppedAt".into(), json!(format!("context at {step}: {e}")));
                return Err(Halt);
            }
        };
        let writer = self.writer.clone();
        let data = if let Some(answer) = expert {
            let pick = Pick::from_json(&answer["expertModel"]);
            let seq = answer["seq"].as_u64().unwrap_or(0);
            let result = self.call_check_expert(step, round, &pick, prompt, seq, |v| {
                patch::parse(v).map(|_| ())
            });
            self.call_result(step, round, result)?
        } else {
            self.ask(
                step,
                round,
                WRITER_GATEWAY_ROLE,
                &writer,
                &schema(self.patch_schema),
                prompt,
                None,
                |v| patch::parse(v).map(|_| ()),
            )?
        };
        let receipt = if let Some(binding) = repair {
            let result = rr_writer_receipt(&self.journal, binding, step, attempt, &data);
            Some(self.rr_writer_evidence(step, result)?)
        } else {
            None
        };
        let p = patch::parse(&data).expect("validated");
        if p.status == "done" && !p.changes.is_empty() {
            let mut paths = Vec::new();
            let mut baseline = Map::new();
            for change in &p.changes {
                for path in std::iter::once(&change.path)
                    .chain(change.from.iter())
                    .filter(|path| patch::plain(path))
                {
                    if !paths.contains(path) {
                        paths.push(path.clone());
                    }
                }
                let original = change.from.as_ref().unwrap_or(&change.path);
                if patch::plain(original) {
                    baseline.insert(original.clone(), json!(change.base_blob));
                }
            }
            self.record_saved_write(
                step,
                round,
                json!({ "paths": paths, "baselineBlobs": baseline }),
                None,
            )?;
        }
        for q in &p.questions {
            if !self.questions.contains(q) {
                self.questions.push(q.clone());
            }
        }
        if !self.questions.is_empty() {
            self.out.insert("questions".into(), json!(self.questions));
        }
        Ok((p, receipt))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ask(
        &mut self,
        step: &str,
        round: u32,
        role: &str,
        pick: &Pick,
        schema: &Value,
        mut prompt: String,
        writer_workspace: Option<&Path>,
        validate: impl Fn(&Value) -> std::result::Result<(), String>,
    ) -> Step<Value> {
        self.step = step.to_string();
        if role == agent::ROLE && step == "write" && round == 0 {
            let attachments = self.starting_check_attachments()?;
            if !attachments.is_empty() {
                let composed = compose_prompt(&prompt, &attachments);
                prompt = self.infra(step, composed)?;
            }
        }
        let attached = self.attach_remarks(step, round, role, &mut prompt);
        self.infra(step, attached)?;
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role,
            pick,
            schema,
            prompt,
            writer_workspace,
        };
        let browser = if writer_workspace.is_some() {
            Some(&self.browser)
        } else {
            None
        };
        let owner_private_places: Vec<_> = ["configuredPath", "path"]
            .into_iter()
            .filter_map(|key| self.browser[key].as_str().filter(|path| !path.is_empty()))
            .map(|path| (path.to_string(), "<browser>"))
            .collect();
        let result = if role == WRITER_GATEWAY_ROLE || role == agent::ROLE {
            gateway::ask_budgeted_writer(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        } else {
            gateway::ask_budgeted(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        };
        self.call_result(step, round, result)
    }
}
