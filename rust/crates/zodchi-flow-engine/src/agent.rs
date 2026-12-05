//! The agent edits a private export. Only changes the engine can match to the claimed paths and the original
//! worktree blobs are proposed for application. The writer's report is not used as a list of filesystem changes.

use crate::{git::Git, input_common::Scrubber, patch, verify::WriterSettings};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::{
    io,
    path::{Path, PathBuf},
};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};

pub const ROLE: &str = "flow-work";
pub const SCHEMA: &str = include_str!("../../../../roles/package-result.schema.json");
pub const NO_BUILD_RULE: &str =
    "Do not build or run tests. Flow runs the configured verification after handoff.";

pub fn check_writer_role(role: &Value) -> Result<()> {
    if role["mode"] != "work"
        || role["sandbox"] != "workspace-write"
        || role["mcpServers"] != json!([])
    {
        return fail(
            "Agent mode requires a work role with workspace-write and an empty MCP server list.",
        );
    }
    Ok(())
}

pub fn create_writer_cache(settings: &WriterSettings) -> Result<()> {
    if let Some(cache) = &settings.cache {
        fs::create_dir_all(cache)
            .map_err(|error| GatewayError(format!("Cannot create the writer cache: {error}")))?;
    }
    Ok(())
}

pub(crate) fn describe_writer_environment(
    prompt: &mut String,
    settings: &WriterSettings,
    scrubber: &Scrubber,
    private_places: &[(String, &str)],
) {
    let names = settings
        .env
        .keys()
        .map(String::as_str)
        .filter(|name| scrubber.text(name, private_places) == *name)
        .collect::<Vec<_>>();
    if !names.is_empty() {
        let names = names.join(", ");
        prompt.push_str(&format!(
            "\n\nConfigured writer shell variables are {names}."
        ));
    }
}

pub fn prepare(
    source: &Git,
    root: &Path,
    head: &str,
    files: &[String],
    exec: &[String],
    scratch: &Path,
) -> Result<Value> {
    prepare_with_tree(source, root, head, files, exec, scratch, None)
}

pub fn prepare_with_tree(
    source: &Git,
    root: &Path,
    head: &str,
    files: &[String],
    exec: &[String],
    scratch: &Path,
    pinned_tree: Option<&str>,
) -> Result<Value> {
    let mut original = BTreeMap::new();
    for path in files {
        if !patch::plain(path)
            || !patch::no_links(&source.root, path)
            || source.tracked_link(head, path)?
        {
            return fail(format!("Writer workspace cannot safely copy {path}."));
        }
        original.insert(path, source.blob_of_file(path)?);
    }
    let tree = if let Some(pinned) = pinned_tree {
        let mut executable = Vec::new();
        let mut non_exec = Vec::new();
        for path in files {
            match source.entry_at(pinned, path)? {
                Some((mode, _, _)) if mode == "100755" || mode == "100644" => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        match fs::symlink_metadata(source.root.join(path)) {
                            Ok(metadata) if metadata.file_type().is_file() => {
                                if (metadata.permissions().mode() & 0o100 != 0)
                                    != (mode == "100755")
                                {
                                    return fail("Repair writer baseline differs.");
                                }
                            }
                            Ok(_) => {}
                            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    if mode == "100755" {
                        executable.push(path.clone());
                    } else {
                        non_exec.push(path.clone());
                    }
                }
                _ => {}
            }
        }
        source.candidate_tree_exact(head, files, &executable, &non_exec, scratch)?
    } else {
        source.candidate_tree(head, files, exec, scratch)?
    };
    source.export(&tree, root, scratch)?;
    let writer = Git::new(root);
    writer.run(&["init", "-q", "--template=", "-b", "flow-writer"])?;
    source.copy_fork_marker(&writer)?;
    writer.run(&["add", "-f", "-A", "--", "."])?;
    #[cfg(windows)]
    if pinned_tree.is_some() {
        let listing = source.output(&["ls-tree", "-r", "-z", &tree], &[], None)?;
        if !listing.status.success() {
            return fail("Cannot list writer snapshot modes.");
        }
        let listing = std::str::from_utf8(&listing.stdout)
            .map_err(|_| GatewayError("Writer snapshot has a non-UTF-8 path.".into()))?;
        let mut executable = Vec::new();
        let mut non_exec = Vec::new();
        for entry in listing.split('\0').filter(|entry| !entry.is_empty()) {
            let (header, path) = entry
                .split_once('\t')
                .ok_or_else(|| GatewayError("Invalid writer snapshot entry.".into()))?;
            match header.split_whitespace().next() {
                Some("100755") => executable.push(path),
                Some("100644") => non_exec.push(path),
                _ => continue,
            }
        }
        for (chmod, paths) in [("--chmod=+x", executable), ("--chmod=-x", non_exec)] {
            for group in paths.chunks(100) {
                let mut args = vec!["update-index", chmod, "--"];
                args.extend_from_slice(group);
                writer.run(&args)?;
            }
        }
    }
    writer.run(&[
        "-c",
        "user.name=Zodchi",
        "-c",
        "user.email=flow@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-q",
        "--no-verify",
        "--allow-empty",
        "-m",
        "Flow writer workspace",
    ])?;
    if !writer.test(&["diff", "--quiet", "--exit-code"])? {
        return fail("The writer export differs from its local Git baseline.");
    }
    let mut before = BTreeMap::new();
    for path in files {
        if source.blob_of_file(path)? != original[path] {
            return fail(format!(
                "{path} changed while the writer's snapshot was prepared."
            ));
        }
        let exported = writer.blob_of_file(path)?;
        before.insert(
            path,
            json!({ "original": original[path], "exported": exported }),
        );
    }
    Ok(json!({ "before": before, "tree": tree, "workspace": root }))
}

pub fn workspace(receipt: &Value) -> Result<PathBuf> {
    receipt["workspace"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .ok_or_else(|| {
            GatewayError(
                "The saved writer workspace is missing. Its recorded model calls were kept.".into(),
            )
        })
}

/// Pin the state of the retained writer export, including the bytes of dirty
/// files and its Git baseline. A resume must inspect the same proposal.
pub fn writer_state(root: &Path, claimed: &[String]) -> Result<(Vec<String>, String)> {
    let git = Git::new(root);
    Git::with_preview(|| {
        let paths = git.dirty()?;
        let snapshot = workspace_snapshot_with_dirty(root, claimed, &paths)?;
        let head = git.rev_once("HEAD")?;
        let modes = git.run(&["diff", "HEAD", "--summary", "--no-renames"])?;
        let digest = sha256_hex(
            json!({
                "head": head, "paths": paths, "snapshot": snapshot, "summary": modes,
            })
            .to_string(),
        );
        Ok((paths, digest))
    })
}

/// Fingerprint the claimed files and any other paths the writer dirtied. Git's list excludes scratch
/// and installed dependencies. Hash the working bytes so repeated writes of the same content compare equal.
pub fn workspace_snapshot(root: &Path, files: &[String]) -> Result<Value> {
    let dirty = Git::new(root).dirty()?;
    workspace_snapshot_with_dirty(root, files, &dirty)
}

fn workspace_snapshot_with_dirty(root: &Path, files: &[String], dirty: &[String]) -> Result<Value> {
    let paths: BTreeSet<_> = files.iter().chain(dirty).collect();
    let mut snapshot = BTreeMap::new();
    for path in paths {
        let signature = if !patch::no_links(root, path) {
            "link".into()
        } else {
            let file = root.join(path);
            match fs::symlink_metadata(&file) {
                Ok(info) if info.is_file() => {
                    let mut digest = Sha256::new();
                    io::copy(&mut fs::File::open(file)?, &mut digest).map_err(|error| {
                        GatewayError(format!("Cannot snapshot writer path {path}: {error}"))
                    })?;
                    format!("{:x}", digest.finalize())
                }
                Ok(_) => "non-file".into(),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    "missing".into()
                }
                Err(error) => return fail(format!("Cannot snapshot writer path {path}: {error}")),
            }
        };
        snapshot.insert(path, signature);
    }
    Ok(json!(snapshot))
}

pub enum Changes {
    Scoped(Vec<patch::Change>),
    Outside(Vec<String>),
}

pub fn changes(root: &Path, source: &Git, snapshot: &Value, files: &[String]) -> Result<Changes> {
    changes_inner(root, source, snapshot, files, false).map(|(changes, _)| changes)
}

/// Capture executable postimages for repair writers alongside their byte changes.
pub fn repair_changes(
    root: &Path,
    source: &Git,
    snapshot: &Value,
    files: &[String],
) -> Result<(Changes, BTreeMap<String, bool>)> {
    changes_inner(root, source, snapshot, files, true)
}

fn changes_inner(
    root: &Path,
    source: &Git,
    snapshot: &Value,
    files: &[String],
    repair: bool,
) -> Result<(Changes, BTreeMap<String, bool>)> {
    let git = Git::new(root);
    let outside: Vec<_> = git
        .dirty()?
        .into_iter()
        .filter(|path| patch::claimed_as(files, path).is_none())
        .collect();
    if !outside.is_empty() {
        return Ok((Changes::Outside(outside), BTreeMap::new()));
    }
    let mut changes = Vec::new();
    let mut modes = BTreeMap::new();
    #[cfg(windows)]
    let mut rename_candidates: BTreeMap<String, (Vec<bool>, Vec<&str>)> = BTreeMap::new();
    let mut source_dirty = None;
    for path in files {
        if !patch::no_links(root, path) {
            return fail(format!(
                "The agent replaced {path} with a link or added a link on its way."
            ));
        }
        let before = &snapshot["before"][path];
        let bytes = match fs::read(root.join(path)) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let after = bytes
            .as_ref()
            .map(|bytes| source.blob_of(bytes))
            .transpose()?;
        let tree = snapshot["tree"].as_str().unwrap_or("");
        let prior_exec = repair
            && source
                .entry_at(tree, path)?
                .is_some_and(|entry| entry.0 == "100755");
        let current_exec = if repair && after.is_some() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::metadata(root.join(path))?.permissions().mode() & 0o100 != 0
            }
            #[cfg(not(unix))]
            {
                let indexed = git.index_mode(path)?;
                let baseline = git.entry_at("HEAD", path)?.map(|entry| entry.0);
                if indexed != baseline {
                    indexed.as_deref() == Some("100755")
                } else {
                    prior_exec
                }
            }
        } else {
            false
        };
        let original = if before.is_object() {
            if after.as_deref() == before["exported"].as_str()
                && (!repair || current_exec == prior_exec)
            {
                continue;
            }
            before["original"].as_str().map(String::from)
        } else {
            // This path was approved after the snapshot. The live path must still be clean and agree with
            // the same candidate tree the agent saw. Work already staged by a different package stays put.
            if source_dirty.is_none() {
                source_dirty = Some(source.dirty()?);
            }
            let tree = snapshot["tree"].as_str().unwrap_or("");
            if patch::claimed_as(source_dirty.as_ref().expect("loaded dirty paths"), path).is_some()
                || !patch::no_links(&source.root, path)
                || source.tracked_link("HEAD", path)?
                || source.entry_at(tree, path)? != source.entry_at("HEAD", path)?
            {
                return fail(format!(
                    "Approved path {path} changed in the checkout since the writer snapshot."
                ));
            }
            source.blob_of_file(path)?
        };
        let op = match (&original, &bytes) {
            (None, Some(_)) => "create",
            (Some(_), None) => "delete",
            (Some(_), Some(_)) => "modify",
            (None, None) => continue,
        };
        #[cfg(windows)]
        if repair {
            match (&original, &after) {
                (Some(base), None) => {
                    let blob = before["exported"].as_str().unwrap_or(base);
                    let (sources, _) = rename_candidates.entry(blob.to_owned()).or_default();
                    sources.push(prior_exec);
                }
                (None, Some(blob)) => {
                    let (_, destinations) = rename_candidates.entry(blob.clone()).or_default();
                    destinations.push(path);
                }
                _ => {}
            }
        }
        changes.push(patch::Change {
            op: op.into(),
            path: path.clone(),
            from: None,
            base_blob: original,
            content: bytes,
            edits: None,
        });
        if repair && after.is_some() {
            modes.insert(path.clone(), current_exec);
        }
    }
    // An unstaged Windows move leaves no mode at the destination. Only pair
    // identical bytes with a single deleted source and a single created path.
    #[cfg(windows)]
    for (sources, destinations) in rename_candidates.into_values() {
        if let ([source_exec], [destination]) = (sources.as_slice(), destinations.as_slice()) {
            let executable = git
                .index_mode(destination)?
                .map_or(*source_exec, |mode| mode == "100755");
            modes.insert((*destination).to_owned(), executable);
        }
    }
    if !repair
        && git
            .run(&["diff", "HEAD", "--summary", "--no-renames"])?
            .lines()
            .any(|line| line.starts_with(" mode change "))
    {
        return fail(
            "The agent changed a file mode. Set permissions as a separate reviewed change.",
        );
    }
    Ok((Changes::Scoped(changes), modes))
}

pub fn validate(value: &Value) -> std::result::Result<(), String> {
    match value["status"].as_str() {
        Some("done" | "more" | "question" | "blocked")
            if value["summary"].is_string() && value["questions"].is_array() =>
        {
            Ok(())
        }
        _ => Err("the agent report requires status, summary and questions".into()),
    }
}

#[cfg(all(test, windows))]
#[test]
fn unstaged_repair_rename_inherits_mode_until_destination_is_staged() -> Result<()> {
    let root = std::env::temp_dir().join(format!("repair-rename-{:016x}", rand::random::<u64>()));
    let source = Git::new(&root.join("source"));
    fs::create_dir_all(&source.root)?;
    source.run(&["init", "-q", "--template="])?;
    fs::write(source.root.join("old.sh"), b"exit 0")?;
    source.run(&["add", "--chmod=+x", "--", "old.sh"])?;
    source.run(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "-qm",
        "baseline",
    ])?;

    let writer = root.join("writer");
    let paths = ["new.sh".to_owned(), "old.sh".to_owned()];
    let tree = source.rev("HEAD^{tree}")?;
    let snapshot = prepare_with_tree(
        &source,
        &writer,
        &source.rev("HEAD")?,
        &paths,
        &[],
        &root.join("scratch"),
        Some(&tree),
    )?;
    fs::rename(writer.join("old.sh"), writer.join("new.sh"))?;
    let capture = || Git::with_preview(|| repair_changes(&writer, &source, &snapshot, &paths));
    let (changes, modes) = capture()?;
    let Changes::Scoped(changes) = changes else {
        panic!("both rename endpoints are claimed");
    };
    let endpoints: Vec<_> = changes
        .iter()
        .map(|change| (change.op.as_str(), change.path.as_str()))
        .collect();
    assert_eq!(endpoints, [("create", "new.sh"), ("delete", "old.sh")]);
    assert_eq!(modes, BTreeMap::from([("new.sh".into(), true)]));

    Git::new(&writer).run(&["add", "--chmod=-x", "--", "new.sh"])?;
    assert_eq!(capture()?.1, BTreeMap::from([("new.sh".into(), false)]));
    drop(source);
    fs::remove_dir_all(root)?;
    Ok(())
}
