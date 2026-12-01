use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[path = "automatic_context_selection.rs"]
mod automatic_context_selection;
use automatic_context_selection::select_automatic_context;

fn git_bytes(git: &Git, args: &[&str]) -> Result<Vec<u8>> {
    let out = git.output(args, &[], None)?;
    if !out.status.success() {
        return fail(format!(
            "Git automatic context discovery failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

pub fn plan_automatic_context(
    git: &Git,
    args: &Args,
    target_tip: &str,
    base: &str,
    explicit: &[(String, String)],
) -> Result<Value> {
    let limit = LIMIT_PROMPT / 2;
    let mut touched: BTreeMap<Vec<u8>, bool> = BTreeMap::new();
    if target_tip != base {
        let range = format!("{target_tip}..{base}");
        let commits = git.run(&["rev-list", "--parents", &range])?;
        if !commits.is_empty() {
            // A descendant cannot also be hidden in that boundary's ancestry.
            let ancestry = git.run(&["rev-list", "--parents", target_tip])?;
            for line in ancestry.lines() {
                let ids: Vec<_> = line.split_whitespace().collect();
                if ids.len() == 1 {
                    let object = git_bytes(git, &["cat-file", "commit", ids[0]])?;
                    if object
                        .split(|byte| *byte == b'\n')
                        .take_while(|line| !line.is_empty())
                        .any(|line| line.starts_with(b"parent "))
                    {
                        let after_boundary = format!("{}..{base}", ids[0]);
                        let descendants =
                            git.run(&["rev-list", "--ancestry-path", &after_boundary])?;
                        let descendants: BTreeSet<_> = descendants.lines().collect();
                        if commits
                            .lines()
                            .filter_map(|line| line.split_whitespace().next())
                            .any(|id| !descendants.contains(id))
                        {
                            return fail("Cannot discover automatic review context across a shallow boundary.");
                        }
                    }
                }
            }
        }
        for line in commits.lines() {
            let ids: Vec<_> = line.split_whitespace().collect();
            let Some(commit) = ids.first() else { continue };
            if ids.len() == 1 {
                let object = git_bytes(git, &["cat-file", "commit", commit])?;
                if object
                    .split(|byte| *byte == b'\n')
                    .take_while(|line| !line.is_empty())
                    .any(|line| line.starts_with(b"parent "))
                {
                    return fail(
                        "Cannot discover automatic review context across a shallow boundary.",
                    );
                }
            }
            let parents: Vec<Option<&str>> = if ids.len() == 1 {
                vec![None]
            } else {
                ids[1..].iter().copied().map(Some).collect()
            };
            let mut common: Option<BTreeMap<Vec<u8>, bool>> = None;
            for parent in parents {
                let mut command = vec![
                    "diff-tree",
                    "-r",
                    "--no-commit-id",
                    "--name-status",
                    "-z",
                    "--no-renames",
                ];
                if let Some(parent) = parent {
                    command.push(parent);
                    command.push(commit);
                } else {
                    command.push("--root");
                    command.push(commit);
                }
                let data = git_bytes(git, &command)?;
                let mut fields = data.split(|b| *b == 0).filter(|s| !s.is_empty());
                let mut changes = BTreeMap::new();
                while let Some(status) = fields.next() {
                    let path = fields
                        .next()
                        .ok_or_else(|| GatewayError("Invalid Git diff output.".into()))?;
                    changes.insert(path.to_vec(), status.first() != Some(&b'D'));
                }
                common = Some(match common {
                    None => changes,
                    Some(mut previous) => {
                        previous.retain(|path, changed| {
                            if let Some(other) = changes.get(path) {
                                *changed |= *other;
                                true
                            } else {
                                false
                            }
                        });
                        previous
                    }
                });
            }
            for (path, changed) in common.unwrap_or_default() {
                *touched.entry(path).or_default() |= changed;
            }
        }
    }
    let explicit_paths: BTreeSet<&str> = explicit.iter().map(|(p, _)| p.as_str()).collect();
    let remaining = explicit
        .iter()
        .fold(limit, |left, (_, text)| left.saturating_sub(text.len()));
    let mut unsafe_count = 0usize;
    let mut candidates: Vec<(String, usize)> = Vec::new();
    let mut omitted: BTreeMap<String, &str> = BTreeMap::new();
    for (raw, changed) in touched {
        let Ok(path) = String::from_utf8(raw) else {
            unsafe_count += 1;
            continue;
        };
        if explicit_paths.contains(path.as_str()) || !args::is_protected(args, &path) {
            continue;
        }
        if !review_source::source_path(&path) {
            unsafe_count += 1;
            continue;
        }
        let Some((mode, kind, blob)) = git.entry_at(base, &path)? else {
            omitted.insert(path, "deleted");
            continue;
        };
        if !changed {
            continue;
        }
        if !mode.starts_with("100") || kind != "blob" {
            omitted.insert(path, "not-regular");
            continue;
        }
        let size = git
            .run(&["cat-file", "-s", &blob])?
            .trim()
            .parse::<usize>()
            .map_err(|_| GatewayError("Invalid Git blob size.".into()))?;
        if size > remaining {
            omitted.insert(path, "size");
            continue;
        }
        let bytes = git.show(base, &path)?.ok_or_else(|| {
            GatewayError("Git blob disappeared during automatic context discovery.".into())
        })?;
        if std::str::from_utf8(&bytes).is_err() || bytes.contains(&0) {
            omitted.insert(path, "non-text");
            continue;
        }
        candidates.push((path, size));
    }
    let explicit_sizes: Vec<_> = explicit
        .iter()
        .map(|(p, s)| (p.as_str(), s.len()))
        .collect();
    let changed_sizes: Vec<_> = candidates.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    let (selected, too_large) = select_automatic_context(&explicit_sizes, &changed_sizes, limit);
    let selected: Vec<_> = selected
        .into_iter()
        .map(|path| {
            let bytes = candidates
                .iter()
                .find(|(p, _)| p.as_str() == path)
                .unwrap()
                .1;
            json!({"path": path, "bytes": bytes})
        })
        .collect();
    for path in too_large {
        omitted.insert(path.to_string(), "size");
    }
    let omitted: Vec<_> = omitted
        .into_iter()
        .map(|(path, reason)| json!({"path": path, "reason": reason}))
        .collect();
    Ok(
        json!({"targetTip": target_tip, "limitBytes": limit, "selected": selected, "omitted": omitted, "unsafePathCount": unsafe_count}),
    )
}
