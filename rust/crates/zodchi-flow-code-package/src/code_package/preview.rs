use super::*;

pub(super) fn expert_file_sizes(
    git: &Git,
    seed: &str,
    args: &Args,
    attachments: &mut Vec<Value>,
) -> Result<String> {
    let mut lines = Vec::new();
    for path in &args.files {
        let file = if args.isolated {
            // The future private checkout does not exist during preview. Read source sizes from its pinned tree.
            let entry = git
                .entry_at(seed, path)?
                .filter(|(mode, kind, _)| mode.starts_with("100") && kind == "blob");
            if let Some((_, _, blob)) = entry {
                let size = git
                    .run(&["cat-file", "-s", &blob])?
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| {
                        GatewayError(format!("Git could not report the size of {path}."))
                    })?;
                Some(size)
            } else {
                None
            }
        } else {
            // A file the writer cannot read has no attachment to size.
            writer_worktree_path(git, seed, path)
                .ok()
                .and_then(|path| path.metadata().ok())
                .filter(std::fs::Metadata::is_file)
                .map(|file| file.len())
        };
        if let Some(bytes) = file {
            // Each blob ID in the manifest has the same byte length as the seed commit ID.
            lines.push(writer_file_line(path, Some(seed), ""));
            attachments.push(json!({ "path": path, "bytes": bytes }));
        } else {
            lines.push(writer_file_line(path, None, ""));
        }
    }
    Ok(lines.join("\n"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preview_writer_prompt(
    args: &Args,
    plan: &verify::Plan,
    id: &str,
    browser: &Value,
    git: &Git,
    seed: &str,
    brief: &str,
    history: &Value,
    places: &[(String, &str)],
) -> Result<Value> {
    let mut attachments =
        vec![json!({ "path": "brief", "bytes": input_attachment(brief, places).len() })];
    if history.is_object() {
        attachments
            .push(json!({ "path": "previous-package.json", "bytes": history.to_string().len() }));
    }
    let checks = check_rules(args, plan);
    let (preamble, files, rules) = if args.agent {
        let files = agent_boundary(&args.files);
        let mut text = agent_preamble("write", id, &files, "", browser, args, plan);
        text.push_str("\n\n");
        text.push_str(&writer_turn_budget(
            args.budget().is_some(),
            args.continuations,
        ));
        (text, files.len(), agent_rules(args.wave).len())
    } else {
        let files = expert_file_sizes(git, seed, args, &mut attachments)?;
        let size = files.len();
        let rules = expert_rules(args);
        (
            expert_preamble(WRITE, "write", id, files, &rules, &checks, vec![]),
            size,
            rules.len(),
        )
    };
    let instructions = preamble.len().saturating_sub(files + rules + checks.len());
    Ok(json!({
        "sections": [
            { "name": "instructions", "bytes": instructions },
            { "name": "files", "bytes": files },
            { "name": "rules", "bytes": rules },
            { "name": "checkRules", "bytes": checks.len() },
        ],
        "attachments": attachments,
    }))
}

/// Separate the origin displayed in the preview from the endpoint used for its read-only preflight.
/// Keep a reverse proxy's path prefix on the endpoint, and discard URL components it does not use.
pub(super) fn preview_server(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (authority, suffix) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if authority
        .bytes()
        .any(|byte| !byte.is_ascii_graphic() || matches!(byte, b'\\' | b'\'' | b'"'))
    {
        return None;
    }
    let host = match authority.split_once('@') {
        Some((_, host)) if !host.contains('@') => host,
        Some(_) => return None,
        None => authority,
    };
    if host.is_empty() {
        return None;
    }
    let path = suffix.split(['?', '#']).next().unwrap_or("");
    let origin = format!("{scheme}://{host}");
    Some((format!("{origin}{path}"), origin))
}

pub(super) fn preview_pick(pick: &Pick, origin: Option<&str>) -> Value {
    let route = match (pick.provider.as_str(), origin) {
        ("claude", _) => "claude cli".into(),
        (_, Some(origin)) => format!("company server {origin}"),
        _ => "local codex gateway".into(),
    };
    json!({ "provider": pick.provider, "model": pick.model, "effort": pick.effort, "route": route })
}

pub fn dry_run(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    Git::with_preview(|| start_run(raw, StartMode::DryRun, require_workflow))
}
