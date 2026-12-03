#[cfg(test)]
#[path = "../../tests/support/tests_first_contract.rs"]
mod fixture_contract;
#[cfg(test)]
mod phase_budget;
mod registration;

use self::registration::{inline_registrations, registered_policy, validate_target};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zodchi_core::util::{fail, pretty, sha256_hex, GatewayError, Result};
use zodchi_flow_engine::args::{
    preparation_array as array, preparation_check_id as check_id,
    preparation_git_bytes as git_bytes, preparation_git_text as git_text,
    preparation_identifier as identifier, preparation_object as object,
    preparation_ordinary_metadata as ordinary_metadata, preparation_path as safe_path,
    preparation_string as string, read_preparation_artifact as artifact_bytes,
    validate_preparation_command as validate_command,
};
use zodchi_flow_engine::{
    args,
    checks::{CheckBatch, CommandEnvironment, ProjectPaths},
    git::Git,
    journal::Journal,
    verify::{
        levels::{NamedPhase, Policy},
        Plan,
    },
};

type ParentEntries = BTreeMap<String, (String, String)>;
type Overlay = BTreeMap<String, Vec<u8>>;
type FileImages = BTreeMap<String, FileImage>;

struct PhaseInvocation<'a> {
    binding: &'a Value,
    number: usize,
    formatted: Option<&'a str>,
    test: Option<&'a str>,
    marker: Option<&'a str>,
}

struct PhaseResults {
    red: Overlay,
    tree: Value,
    checks: Vec<Value>,
    fixture_validation: &'static str,
}

const INVALID: &str = "tests-first: invalid manifest";
const STAGING: &str = "tests-first: staging contains unexpected changes";
const SCRATCH: &str = "tests-first: unsupported or executable scratch declaration";
const UNSAFE_PATH: &str = "tests-first: unsafe or duplicate path";
const UNKNOWN: &str = "tests-first: preparation outcome unknown";
const PRIOR: &str = "tests-first: prior blob does not match";
const ARTIFACT: &str = "tests-first: artifact missing or changed";
const PIN_DIFFERS: &str = "tests-first: preparation pin differs";
const INVALID_CHECK: &str = "tests-first: invalid check ID";
const CHECK_FAILED: &str = "tests-first: preparation check failed";

fn invalid() -> GatewayError {
    GatewayError(INVALID.into())
}

fn staging() -> GatewayError {
    GatewayError(STAGING.into())
}

fn scratch_error() -> GatewayError {
    GatewayError(SCRATCH.into())
}

pub struct Preparation<'a> {
    pub raw: &'a Value,
    pub git: &'a Git,
    pub parent: &'a str,
    pub artifacts: &'a Path,
    pub home: &'a Path,
}

fn target_name(text: &str) -> bool {
    !text.is_empty() && text.len() <= 128 && text.split("::").all(identifier)
}

fn parent_entries(git: &Git, tree: &str) -> Result<ParentEntries> {
    let output = git_bytes(
        git,
        &["--no-replace-objects", "ls-tree", "-r", "-t", "-z", tree],
    )?;
    let mut entries = BTreeMap::new();
    let mut folded = BTreeSet::new();
    for row in output
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let row = std::str::from_utf8(row).map_err(|_| GatewayError(UNSAFE_PATH.into()))?;
        let (header, path) = row.split_once('\t').ok_or_else(invalid)?;
        let parts: Vec<_> = header.split(' ').collect();
        if parts.len() != 3 || !safe_path(path) || !folded.insert(path.to_lowercase()) {
            return fail(UNSAFE_PATH);
        }
        entries.insert(
            path.to_string(),
            (parts[0].to_string(), parts[2].to_string()),
        );
    }
    Ok(entries)
}

fn validate_scratch(
    manifest: &Value,
    claims: &[String],
    entries: &ParentEntries,
    git: &Git,
) -> Result<()> {
    let interface = &manifest["interface"];
    let mut combined = String::new();
    let mut seen = BTreeSet::new();
    for item in array(&interface["scratch"])? {
        object(item, &["path", "prior", "anchor", "text", "bodies"])?;
        let path = string(&item["path"])?;
        if !claims.iter().any(|claim| claim == path) || !seen.insert(path.to_lowercase()) {
            return fail(UNSAFE_PATH);
        }
        let expected = string(&item["prior"])?;
        args::validate_preparation_prior(entries, path, expected)?;
        if (expected == "absent") != item.get("anchor").is_none() {
            return fail(INVALID);
        }
        if expected != "absent" {
            let anchor = string(&item["anchor"])?;
            let source = git_bytes(git, &["--no-replace-objects", "cat-file", "blob", expected])?;
            let source = std::str::from_utf8(&source).map_err(|_| invalid())?;
            if !anchor.ends_with('\n')
                || anchor[..anchor.len() - 1].contains('\n')
                || source
                    .match_indices(anchor)
                    .filter(|(offset, _)| {
                        *offset == 0 || source.as_bytes().get(offset - 1) == Some(&b'\n')
                    })
                    .count()
                    != 1
            {
                return fail(INVALID);
            }
        }
        let text = string(&item["text"])?;
        combined.push_str(text);
        let mut witnesses = BTreeMap::new();
        for body in array(&item["bodies"])? {
            object(body, &["line", "body"])?;
            let line = body["line"]
                .as_u64()
                .and_then(|line| usize::try_from(line).ok())
                .filter(|line| *line > 0 && *line <= text.lines().count())
                .ok_or_else(scratch_error)?;
            let body = string(&body["body"])?;
            if !matches!(body, "{ ::std::process::abort() }" | "{}")
                || (body == "{}"
                    && array(&manifest["frozen"])?
                        .iter()
                        .any(|frozen| frozen["checks"].get("fixture").is_some()))
                || witnesses.insert(line, body).is_some()
            {
                return fail(SCRATCH);
            }
        }
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.contains("fn ") {
                let body = witnesses.remove(&(index + 1));
                let explicit_unit = line.ends_with("-> ();");
                let parentheses = if explicit_unit { 2 } else { 1 };
                if !(line.starts_with("fn ") || line.starts_with("pub fn "))
                    || !line.ends_with(';')
                    || !args::preparation_declaration_surface(line)
                    || line.matches(';').count() != 1
                    || line.matches('(').count() != parentheses
                    || line.matches(')').count() != parentheses
                    || !line.bytes().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(
                                b,
                                b' ' | b'_'
                                    | b':'
                                    | b','
                                    | b'&'
                                    | b'\''
                                    | b'<'
                                    | b'>'
                                    | b'-'
                                    | b'('
                                    | b')'
                                    | b';'
                            )
                    })
                    || body.is_none()
                    || (body == Some("{}") && line.contains("->") && !explicit_unit)
                {
                    return fail(SCRATCH);
                }
            } else if line.starts_with("type ") || line.starts_with("pub type ") {
                if !line.ends_with(';')
                    || !args::preparation_declaration_surface(line)
                    || line.matches(';').count() != 1
                    || line.matches('=').count() != 1
                    || !line.bytes().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(
                                b,
                                b' ' | b'_'
                                    | b':'
                                    | b','
                                    | b'&'
                                    | b'\''
                                    | b'<'
                                    | b'>'
                                    | b'='
                                    | b';'
                            )
                    })
                {
                    return fail(SCRATCH);
                }
            } else if !(line.starts_with("use ")
                || line.starts_with("pub use ")
                || line.starts_with("pub struct ")
                || line.starts_with("struct ")
                || line.starts_with("pub enum ")
                || line.starts_with("enum "))
                || !args::preparation_declaration_surface(line)
                || line.contains(['=', '#', '!', '(', ')'])
                || line.matches(';').count() > 1
                || (line.contains(';') && !line.ends_with(';'))
                || (line.contains('{')
                    && !line.starts_with("use ")
                    && !line.starts_with("pub use ")
                    && (line.matches('{').count() != 1
                        || line.matches('}').count() != 1
                        || !line.ends_with('}')))
            {
                return fail(SCRATCH);
            }
        }
        if !witnesses.is_empty() {
            return fail(SCRATCH);
        }
    }
    if interface["text"].as_str() != Some(combined.as_str()) {
        return fail(SCRATCH);
    }
    Ok(())
}

struct Admitted {
    pin: Value,
    overlay: Overlay,
}

struct FileImage {
    mode: String,
    bytes: Vec<u8>,
}

fn parent_image(git: &Git, entries: &ParentEntries) -> Result<FileImages> {
    let mut image = BTreeMap::new();
    for (path, (mode, blob)) in entries {
        if mode == "040000" {
            continue;
        }
        if mode != "100644" && mode != "100755" {
            return fail(UNSAFE_PATH);
        }
        image.insert(
            path.clone(),
            FileImage {
                mode: mode.clone(),
                bytes: git_bytes(git, &["--no-replace-objects", "cat-file", "blob", blob])?,
            },
        );
    }
    Ok(image)
}

fn object_directory(git: &Git) -> Result<PathBuf> {
    let path = git_text(git, &["rev-parse", "--git-path", "objects"])?;
    let path = Path::new(&path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        git.root.join(path)
    };
    let absolute = std::path::absolute(absolute)?;
    for ancestor in absolute.ancestors() {
        let meta = std::fs::symlink_metadata(ancestor)?;
        if !meta.is_dir() || !ordinary_metadata(&meta) {
            return fail(INVALID);
        }
    }
    let path = std::fs::canonicalize(absolute)?;
    if path.to_str().is_none_or(|text| text.contains(['\n', '\r'])) {
        return fail(INVALID);
    }
    Ok(path)
}

fn private_git(git: &Git, args: &[&str], input: Option<&[u8]>) -> Result<String> {
    let env = [
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ("GIT_CONFIG_SYSTEM", "/dev/null".into()),
        ("GIT_CONFIG_PARAMETERS", "".into()),
        ("GIT_CONFIG_COUNT", "0".into()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "".into()),
        ("GIT_NO_REPLACE_OBJECTS", "1".into()),
        ("GIT_NO_LAZY_FETCH", "1".into()),
        ("GIT_TERMINAL_PROMPT", "0".into()),
    ];
    let output = git.output(args, &env, input)?;
    if !output.status.success() {
        return fail(STAGING);
    }
    let text = String::from_utf8(output.stdout).map_err(|_| staging())?;
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn joined(root: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(root.to_path_buf(), |parent, part| parent.join(part))
}

fn materialize(
    stage: &Path,
    parent: &str,
    format: &str,
    alternate: &Path,
    image: &FileImages,
    overlay: &Overlay,
) -> Result<String> {
    let git = Git::new(stage);
    private_git(
        &git,
        &[
            "init",
            "--quiet",
            "--template=",
            &format!("--object-format={format}"),
        ],
        None,
    )?;
    let alternate = alternate.to_string_lossy();
    #[cfg(windows)]
    let alternate = {
        let path = alternate
            .strip_prefix(r"\\?\UNC\")
            .map(|path| format!("//{path}"))
            .unwrap_or_else(|| {
                alternate
                    .strip_prefix(r"\\?\")
                    .unwrap_or(&alternate)
                    .to_string()
            });
        path.replace('\\', "/")
    };
    std::fs::write(
        stage
            .join(".git")
            .join("objects")
            .join("info")
            .join("alternates"),
        format!("{alternate}\n"),
    )?;
    private_git(&git, &["read-tree", parent], None)?;
    std::fs::write(stage.join(".git").join("HEAD"), format!("{parent}\n"))?;
    for (path, file) in image {
        let bytes = overlay.get(path).unwrap_or(&file.bytes);
        let target = joined(stage, path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                &target,
                std::fs::Permissions::from_mode(if file.mode == "100755" { 0o755 } else { 0o644 }),
            )?;
        }
    }
    for (path, bytes) in overlay {
        let mode = image.get(path).map_or("100644", |file| file.mode.as_str());
        if !image.contains_key(path) {
            let target = joined(stage, path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))?;
            }
        }
        let blob = private_git(
            &git,
            &["hash-object", "--no-filters", "-w", "--stdin"],
            Some(bytes),
        )?;
        private_git(
            &git,
            &["update-index", "--add", "--cacheinfo", mode, &blob, path],
            None,
        )?;
    }
    private_git(&git, &["write-tree"], None)
}

fn stub_overlay(manifest: &Value, image: &FileImages, red: &Overlay) -> Result<Overlay> {
    let mut overlay = red.clone();
    for scratch in array(&manifest["interface"]["scratch"])? {
        let path = string(&scratch["path"])?;
        let text = string(&scratch["text"])?;
        let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
        for witness in array(&scratch["bodies"])? {
            let index = witness["line"]
                .as_u64()
                .and_then(|line| usize::try_from(line).ok())
                .and_then(|line| line.checked_sub(1))
                .ok_or_else(scratch_error)?;
            let body = string(&witness["body"])?;
            let line = lines.get_mut(index).ok_or_else(scratch_error)?;
            let terminator = line.rfind(';').ok_or_else(scratch_error)?;
            line.replace_range(terminator..=terminator, &format!(" {body}"));
        }
        let insert = lines.concat();
        let original = red
            .get(path)
            .or_else(|| image.get(path).map(|file| &file.bytes));
        let result = if scratch["prior"] == "absent" {
            insert
        } else {
            let original = original.ok_or_else(|| GatewayError(PRIOR.into()))?;
            let source = std::str::from_utf8(original).map_err(|_| invalid())?;
            let anchor = string(&scratch["anchor"])?;
            let matches: Vec<_> = source
                .match_indices(anchor)
                .filter(|(offset, _)| {
                    *offset == 0 || source.as_bytes().get(offset - 1) == Some(&b'\n')
                })
                .collect();
            if matches.len() != 1 {
                return fail(INVALID);
            }
            let offset = matches[0].0 + anchor.len();
            let mut updated = source.to_string();
            updated.insert_str(offset, &insert);
            updated
        };
        overlay.insert(path.to_string(), result.into_bytes());
    }
    Ok(overlay)
}

type Snapshot = BTreeMap<String, (u32, Vec<u8>)>;

fn snapshot(root: &Path) -> Result<Snapshot> {
    fn visit(root: &Path, current: &Path, result: &mut Snapshot) -> Result<()> {
        for entry in std::fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(|_| staging())?;
            let name = relative.to_str().ok_or_else(staging)?.replace('\\', "/");
            if matches!(
                name.as_str(),
                ".git/zodchi-check-workspace.json" | ".git/zodchi-check-cache.json"
            ) {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path)?;
            if !ordinary_metadata(&meta) {
                return fail(STAGING);
            }
            if meta.is_dir() {
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    0x10000 | (meta.permissions().mode() & 0o7777)
                };
                #[cfg(not(unix))]
                let mode = 0x10000;
                result.insert(name, (mode, Vec::new()));
                visit(root, &path, result)?;
            } else if meta.is_file() {
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o7777
                };
                #[cfg(not(unix))]
                let mode = 0;
                result.insert(name, (mode, std::fs::read(path)?));
            } else {
                return fail(STAGING);
            }
        }
        Ok(())
    }
    let mut result = BTreeMap::new();
    visit(root, root, &mut result).map_err(|_| staging())?;
    Ok(result)
}

fn validate_snapshot(
    before: &Snapshot,
    after: &Snapshot,
    formatted: Option<&str>,
) -> Result<Option<Vec<u8>>> {
    if before.len() != after.len() {
        return fail(STAGING);
    }
    let mut output = None;
    for (path, (mode, bytes)) in before {
        let Some((new_mode, new_bytes)) = after.get(path) else {
            return fail(STAGING);
        };
        if mode != new_mode {
            return fail(STAGING);
        }
        if Some(path.as_str()) == formatted {
            if std::str::from_utf8(new_bytes).is_err() {
                return fail(STAGING);
            }
            output = Some(new_bytes.clone());
        } else if bytes != new_bytes {
            return fail(STAGING);
        }
    }
    if formatted.is_some() && output.is_none() {
        return fail(STAGING);
    }
    Ok(output)
}

fn validate_materialization(
    actual: &Snapshot,
    image: &FileImages,
    overlay: &Overlay,
) -> Result<()> {
    let mut expected = BTreeSet::new();
    let mut directories = BTreeSet::new();
    for path in image.keys().chain(overlay.keys()) {
        expected.insert(path.clone());
        let mut part = path.as_str();
        while let Some((parent, _)) = part.rsplit_once('/') {
            expected.insert(parent.to_string());
            directories.insert(parent.to_string());
            part = parent;
        }
    }
    let actual_paths: BTreeSet<_> = actual
        .keys()
        .filter(|path| *path != ".git" && !path.starts_with(".git/"))
        .cloned()
        .collect();
    if actual_paths != expected {
        return fail(STAGING);
    }
    if directories.iter().any(|path| {
        actual
            .get(path)
            .is_none_or(|(mode, _)| *mode & 0x10000 == 0)
    }) {
        return fail(STAGING);
    }
    for path in image.keys().chain(overlay.keys()) {
        let expected_bytes = overlay
            .get(path)
            .or_else(|| image.get(path).map(|file| &file.bytes))
            .ok_or_else(staging)?;
        let (mode, bytes) = actual.get(path).ok_or_else(staging)?;
        if *mode & 0x10000 != 0 || bytes != expected_bytes {
            return fail(STAGING);
        }
        #[cfg(unix)]
        {
            let expected_mode = if image.get(path).is_some_and(|file| file.mode == "100755") {
                0o755
            } else {
                0o644
            };
            if *mode != expected_mode {
                return fail(STAGING);
            }
        }
    }
    Ok(())
}

fn remove_private(path: &Path) -> Result<()> {
    #[cfg(windows)]
    #[allow(clippy::permissions_set_readonly_false)]
    fn clear_readonly(path: &Path) -> Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if !ordinary_metadata(&meta) {
            return fail(UNKNOWN);
        }
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                clear_readonly(&entry?.path())?;
            }
        } else if meta.is_file() && meta.permissions().readonly() {
            let mut permissions = meta.permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }
    #[cfg(windows)]
    clear_readonly(path)?;
    std::fs::remove_dir_all(path)?;
    if !std::fs::symlink_metadata(path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return fail(UNKNOWN);
    }
    Ok(())
}

fn overlay_tree(
    journal_dir: &Path,
    request: &Preparation<'_>,
    format: &str,
    alternate: &Path,
    image: &FileImages,
    overlay: &Overlay,
) -> Result<String> {
    let stage = journal_dir.join(format!(".tests-first-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&stage)?;
    let result = (|| {
        let tree = materialize(&stage, request.parent, format, alternate, image, overlay)?;
        if tree.len() != request.parent.len()
            || !tree
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return fail(STAGING);
        }
        validate_materialization(&snapshot(&stage)?, image, overlay)?;
        Ok(tree)
    })();
    remove_private(&stage).map_err(|_| GatewayError(UNKNOWN.into()))?;
    result
}

fn journal_begin(journal: &mut Journal, pin: &Value) -> Result<(String, Option<Value>)> {
    let digest = sha256_hex(pretty(pin) + "\n");
    let events: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| {
            matches!(
                event["kind"].as_str(),
                Some(
                    "tests-first admitted"
                        | "tests-first execution intent"
                        | "tests-first prepared"
                )
            )
        })
        .cloned()
        .collect();
    let expected = [
        "tests-first admitted",
        "tests-first execution intent",
        "tests-first prepared",
    ];
    if events.len() > expected.len()
        || events
            .iter()
            .zip(expected)
            .any(|(event, kind)| event["kind"] != kind)
    {
        if events
            .iter()
            .any(|event| event["kind"] == "tests-first execution intent")
        {
            zodchi_flow_engine::checks::reap_unended(journal)
                .map_err(|_| GatewayError(UNKNOWN.into()))?;
        }
        return fail(UNKNOWN);
    }
    if events.iter().any(|event| event["pinSha256"] != digest) {
        if events.len() == 2 {
            zodchi_flow_engine::checks::reap_unended(journal)
                .map_err(|_| GatewayError(UNKNOWN.into()))?;
        }
        return fail(PIN_DIFFERS);
    }
    if events.len() < 2 {
        for name in ["tests-first-receipt.json", "tests-first-logs"] {
            match std::fs::symlink_metadata(journal.file(name)) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => return fail(UNKNOWN),
            }
        }
    }
    let pin_path = journal.file("tests-first-pin.json");
    match std::fs::symlink_metadata(&pin_path) {
        Ok(meta) if meta.is_file() && ordinary_metadata(&meta) => {
            let saved = journal
                .read_verified("tests-first-pin.json", &json!(digest))
                .map_err(|_| GatewayError(PIN_DIFFERS.into()))?;
            let value: Value =
                serde_json::from_str(&saved).map_err(|_| GatewayError(PIN_DIFFERS.into()))?;
            if value != *pin {
                return fail(PIN_DIFFERS);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && events.is_empty() => {
            journal.write_value("tests-first-pin.json", pin)?;
            journal.read_verified("tests-first-pin.json", &json!(digest))?;
        }
        _ => return fail(PIN_DIFFERS),
    }
    if events.len() == 3 {
        let receipt = (|| -> Result<Value> {
            let meta = std::fs::symlink_metadata(journal.file("tests-first-receipt.json"))?;
            if !meta.is_file() || !ordinary_metadata(&meta) {
                return fail(UNKNOWN);
            }
            let saved =
                journal.read_verified("tests-first-receipt.json", &events[2]["receiptSha256"])?;
            let receipt: Value =
                serde_json::from_str(&saved).map_err(|_| GatewayError(UNKNOWN.into()))?;
            if receipt["status"] != "prepared" || receipt["pinSha256"] != digest {
                return fail(UNKNOWN);
            }
            Ok(receipt)
        })();
        match receipt {
            Ok(receipt) => return Ok((digest, Some(receipt))),
            Err(_) => {
                zodchi_flow_engine::checks::reap_unended(journal)
                    .map_err(|_| GatewayError(UNKNOWN.into()))?;
                return fail(UNKNOWN);
            }
        }
    }
    if events.len() == 2 {
        zodchi_flow_engine::checks::reap_unended(journal)
            .map_err(|_| GatewayError(UNKNOWN.into()))?;
        return fail(UNKNOWN);
    }
    if events.is_empty() {
        journal.append(json!({"kind": "tests-first admitted", "pinSha256": digest}))?;
    }
    journal.append(json!({"kind": "tests-first execution intent", "pinSha256": digest}))?;
    Ok((digest, None))
}

fn finish_receipt(journal: &mut Journal, receipt: &Value, pin_digest: &str) -> Result<()> {
    let digest = sha256_hex(pretty(receipt) + "\n");
    if !std::fs::symlink_metadata(journal.file("tests-first-receipt.json"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return fail(UNKNOWN);
    }
    journal.write_value("tests-first-receipt.json", receipt)?;
    journal.read_verified("tests-first-receipt.json", &json!(digest))?;
    journal.append(json!({
        "kind": "tests-first prepared",
        "pinSha256": pin_digest,
        "receiptSha256": digest,
    }))
}

fn test_evidence(log: &str, test: &str, expected_red: bool, marker: Option<&str>) -> bool {
    let status = if expected_red { "FAILED" } else { "ok" };
    let summary = if expected_red {
        "test result: FAILED. 0 passed; 1 failed;"
    } else {
        "test result: ok. 1 passed; 0 failed;"
    };
    let outcome = format!("test {test} ... {status}");
    let lines: Vec<_> = log.lines().collect();
    if lines
        .iter()
        .filter(|line| **line == "running 1 test")
        .count()
        != 1
        || lines
            .iter()
            .filter(|line| **line == outcome.as_str())
            .count()
            != 1
        || lines
            .iter()
            .filter(|line| line.starts_with("test ") && line.contains(" ... "))
            .count()
            != 1
        || lines
            .iter()
            .filter(|line| line.starts_with("test result:"))
            .count()
            != 1
        || !lines.iter().any(|line| line.starts_with(summary))
    {
        return false;
    }
    if !expected_red {
        return !log.contains("error: could not compile")
            && !log.contains("error[E")
            && !log.contains("error: aborting");
    }
    let header = format!("---- {test} stdout ----");
    if lines
        .iter()
        .filter(|line| **line == header.as_str())
        .count()
        != 1
    {
        return false;
    }
    let Some(start) = lines.iter().position(|line| *line == header.as_str()) else {
        return false;
    };
    let tail = &lines[start + 1..];
    let end = tail
        .iter()
        .position(|line| line.starts_with("---- ") || *line == "failures:")
        .unwrap_or(tail.len());
    let outside = lines[..=start].iter().chain(tail[end..].iter());
    if outside.into_iter().any(|line| {
        line.contains("error: could not compile")
            || line.contains("error[E")
            || line.contains("error: aborting")
    }) {
        return false;
    }
    marker.is_some_and(|marker| tail[..end].join("\n").contains(marker))
}

#[allow(clippy::too_many_arguments)]
fn run_phase(
    request: &Preparation<'_>,
    journal: &mut Journal,
    paths: &ProjectPaths,
    plan: &Plan,
    image: &FileImages,
    overlay: &Overlay,
    format: &str,
    alternate: &Path,
    tree: &str,
    phase: PhaseInvocation<'_>,
) -> Result<(Value, Option<Vec<u8>>)> {
    let PhaseInvocation {
        binding,
        number,
        formatted,
        test,
        marker,
    } = phase;
    let role = string(&binding["role"])?;
    let command = string(&binding["command"])?.to_string();
    let timeout = binding["timeoutSec"].as_u64().ok_or_else(invalid)?;
    let step = format!("tests-first phase {number}");
    let logs = journal
        .dir
        .join("tests-first-logs")
        .join(number.to_string());
    let commands = [command];
    let extra = &plan.project().env;
    let batch = CheckBatch {
        step: &step,
        round: 1,
        attempt: 1,
        tree,
        head: Some(request.parent),
        logs: &logs,
        limit: Duration::from_secs(timeout),
        environment: CommandEnvironment {
            repo: None,
            extra: Some(extra),
        },
        checks: ("tests-first", &commands),
        verify: ("tests-first-verify", &[]),
    };
    let before = RefCell::new(None);
    let captured = batch.run_preparation_admitted(
        journal,
        (request.home, paths, plan),
        |stage| {
            if materialize(stage, request.parent, format, alternate, image, overlay)? != tree {
                return fail(STAGING);
            }
            let state = snapshot(stage)?;
            validate_materialization(&state, image, overlay)?;
            *before.borrow_mut() = Some(state);
            Ok(())
        },
        |checkout, evidence| {
            let original = before.borrow();
            let original = original.as_ref().ok_or_else(staging)?;
            let changed = validate_snapshot(original, &snapshot(checkout)?, formatted)?;
            let cache = checkout.join(".git").join("zodchi-check-cache.json");
            let metadata = std::fs::symlink_metadata(&cache).map_err(|_| staging())?;
            if !metadata.is_file()
                || !ordinary_metadata(&metadata)
                || metadata.len() != 2
                || std::fs::read(cache).map_err(|_| staging())? != b"[]"
            {
                return fail(STAGING);
            }
            let failure = match role {
                "fixture" => "tests-first: fixture probe did not run exactly one passing test",
                "expectedRed" => "tests-first: unexpected red result",
                _ => CHECK_FAILED,
            };
            if evidence.len() != 1 || evidence[0]["note"] != "" {
                return fail(failure);
            }
            let code = evidence[0]["exitCode"].as_i64();
            if role == "fixture" || role == "expectedRed" {
                let expected_code = if role == "expectedRed" { 101 } else { 0 };
                let path = logs.join("tests-first-1.log");
                let valid_file = std::fs::symlink_metadata(&path).is_ok_and(|meta| {
                    meta.is_file() && ordinary_metadata(&meta) && meta.len() <= 1_048_576
                });
                let text = if valid_file {
                    std::fs::read_to_string(path).ok()
                } else {
                    None
                };
                if code != Some(expected_code)
                    || !text.as_deref().is_some_and(|text| {
                        test.is_some_and(|test| {
                            test_evidence(text, test, role == "expectedRed", marker)
                        })
                    })
                {
                    return fail(failure);
                }
            } else if code != Some(0) {
                return fail(CHECK_FAILED);
            }
            Ok(json!({
                "result": evidence[0],
                "formatted": changed.map(|bytes| String::from_utf8(bytes).unwrap()),
            }))
        },
    )?;
    let bytes = captured["formatted"]
        .as_str()
        .map(|text| text.as_bytes().to_vec());
    Ok((
        json!({
            "role": role,
            "id": binding["id"],
            "inputTree": tree,
            "result": captured["result"],
        }),
        bytes,
    ))
}

fn admission(request: &Preparation<'_>) -> Result<Admitted> {
    let input_size = request.raw.to_string().len();
    if input_size > 1_048_576 {
        return fail(INVALID);
    }
    let (args, manifest) = args::parse_for_preparation(request.raw).map_err(GatewayError)?;
    args::validate_preparation_claims(request.raw)?;
    if args
        .files
        .iter()
        .any(|claim| claim.eq_ignore_ascii_case(zodchi_flow_engine::verify::CONFIG))
    {
        return fail(UNSAFE_PATH);
    }
    if args.wave
        || request.raw.get("sourceRun").is_some()
        || args
            .base
            .as_deref()
            .is_some_and(|base| base != request.parent)
    {
        return fail(INVALID);
    }
    let format = git_text(request.git, &["rev-parse", "--show-object-format"])?;
    let length = match format.as_str() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return fail(INVALID),
    };
    if request.parent.len() != length
        || !request
            .parent
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || git_text(
            request.git,
            &[
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", request.parent),
            ],
        )? != request.parent
    {
        return fail(INVALID);
    }
    let supplied_top = git_text(
        &Git::new(Path::new(&args.repo)),
        &["rev-parse", "--show-toplevel"],
    )?;
    let actual_top = git_text(request.git, &["rev-parse", "--show-toplevel"])?;
    if std::fs::canonicalize(supplied_top)? != std::fs::canonicalize(&actual_top)? {
        return fail(INVALID);
    }
    let parent_tree = git_text(
        request.git,
        &[
            "--no-replace-objects",
            "rev-parse",
            &format!("{}^{{tree}}", request.parent),
        ],
    )?;
    let entries = parent_entries(request.git, &parent_tree)?;
    for claim in &args.files {
        let expected = entries.get(claim).map_or("absent", |(_, id)| id.as_str());
        args::validate_preparation_prior(&entries, claim, expected)?;
    }
    let root = object(
        manifest,
        &["version", "frozen", "registrations", "interface", "static"],
    )?;
    if root.get("version") != Some(&json!(1)) {
        return fail(INVALID);
    }
    let mut ids = Vec::new();
    let mut roles = Vec::new();
    let mut paths = BTreeSet::new();
    let mut artifact_paths = BTreeSet::new();
    let mut overlay = BTreeMap::new();
    let mut bytes_total = input_size;
    for frozen in array(&manifest["frozen"])? {
        object(
            frozen,
            &["path", "artifact", "sha256", "prior", "target", "checks"],
        )?;
        let path = string(&frozen["path"])?;
        if !safe_path(path)
            || args
                .files
                .iter()
                .any(|claim| claim.to_lowercase() == path.to_lowercase())
            || !paths.insert(path.to_lowercase())
        {
            return fail(UNSAFE_PATH);
        }
        args::validate_preparation_prior(&entries, path, string(&frozen["prior"])?)?;
        let artifact = string(&frozen["artifact"])?;
        if !safe_path(artifact) || !artifact_paths.insert(artifact.to_lowercase()) {
            return fail(UNSAFE_PATH);
        }
        let bytes = artifact_bytes(request.artifacts, artifact)?;
        bytes_total += bytes.len();
        if bytes_total > 1_048_576 {
            return fail(INVALID);
        }
        if std::str::from_utf8(&bytes).is_err() || sha256_hex(&bytes) != string(&frozen["sha256"])?
        {
            return fail(ARTIFACT);
        }
        overlay.insert(path.to_string(), bytes);
        validate_target(request.git, &entries, frozen)?;
        object(
            &frozen["checks"],
            &["format", "compile", "lint", "fixture", "expectedRed"],
        )?;
        for role in ["format", "compile", "lint"] {
            ids.push(check_id(&frozen["checks"][role])?);
            roles.push((role, Some(frozen), None));
        }
        for role in ["fixture", "expectedRed"] {
            if let Some(probe) = frozen["checks"].get(role) {
                object(
                    probe,
                    if role == "fixture" {
                        &["id", "test"]
                    } else {
                        &["id", "test", "marker"]
                    },
                )?;
                ids.push(check_id(&probe["id"])?);
                let test = string(&probe["test"])?;
                if !target_name(test) {
                    return fail(INVALID);
                }
                if role == "expectedRed" && string(&probe["marker"])?.len() > 256 {
                    return fail(INVALID);
                }
                roles.push((role, Some(frozen), Some(test)));
            }
        }
    }
    for registration in array(&manifest["registrations"])? {
        match registration["kind"].as_str() {
            Some("inline" | "policy") => {}
            _ => return fail("tests-first: unsupported registration kind"),
        }
        object(registration, &["kind", "path", "prior", "entries"])?;
        args::validate_preparation_prior(
            &entries,
            string(&registration["path"])?,
            string(&registration["prior"])?,
        )?;
        array(&registration["entries"])?;
    }
    object(&manifest["interface"], &["text", "scratch"])?;
    validate_scratch(manifest, &args.files, &entries, request.git)?;
    inline_registrations(request, manifest, &args.files, &entries, &mut overlay)?;
    if let Some(policy) = registered_policy(request, manifest, &entries)? {
        overlay.insert(
            zodchi_flow_engine::verify::CONFIG.to_string(),
            policy.into_bytes(),
        );
    }
    let mut admitted_paths: Vec<&str> = overlay.keys().map(String::as_str).collect();
    for scratch in array(&manifest["interface"]["scratch"])? {
        admitted_paths.push(string(&scratch["path"])?);
    }
    admitted_paths.extend(args.files.iter().map(String::as_str));
    let mut prefixes = BTreeMap::new();
    for path in &admitted_paths {
        let mut prefix = String::new();
        for component in path
            .split('/')
            .take(path.split('/').count().saturating_sub(1))
        {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if prefixes
                .insert(prefix.to_lowercase(), prefix.clone())
                .is_some_and(|old| old != prefix)
            {
                return fail(UNSAFE_PATH);
            }
        }
    }
    admitted_paths.sort_by_key(|path| path.to_lowercase());
    for (index, path) in admitted_paths.iter().enumerate() {
        let first = path.to_lowercase();
        for other in &admitted_paths[index + 1..] {
            let second = other.to_lowercase();
            if (first == second && path != other)
                || second
                    .strip_prefix(first.as_str())
                    .is_some_and(|tail| tail.starts_with('/'))
            {
                return fail(UNSAFE_PATH);
            }
        }
    }
    drop(admitted_paths);
    if bytes_total > 1_048_576 {
        return fail(INVALID);
    }
    let input_image = parent_image(request.git, &entries)?;
    drop(stub_overlay(manifest, &input_image, &overlay)?);
    ids.push(check_id(&manifest["static"])?);
    roles.push(("static", None, None));
    let paths = ProjectPaths::new(request.home, request.git)?;
    let (policy, plan) = Policy::admit(request.git, request.parent, request.parent, &args, &paths)?
        .ok_or_else(invalid)?;
    if plan.project().env.keys().any(|name| {
        let name = name.to_ascii_uppercase();
        matches!(
            name.as_str(),
            "GIT_DIR"
                | "GIT_WORK_TREE"
                | "GIT_COMMON_DIR"
                | "GIT_OBJECT_DIRECTORY"
                | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
                | "GIT_INDEX_FILE"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_COUNT"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_NAMESPACE"
                | "GIT_REPLACE_REF_BASE"
        ) || name.starts_with("GIT_CONFIG_KEY_")
            || name.starts_with("GIT_CONFIG_VALUE_")
    }) {
        return fail(INVALID);
    }
    let targets: Vec<_> = plan
        .project()
        .env
        .iter()
        .filter(|(name, _)| {
            name.as_str() == "CARGO_TARGET_DIR"
                || (cfg!(windows) && name.eq_ignore_ascii_case("CARGO_TARGET_DIR"))
        })
        .collect();
    if targets.len() > 1 {
        return fail(INVALID);
    }
    {
        let fallback = paths.cache.join("cargo-target");
        let target = targets
            .first()
            .map_or(fallback.as_path(), |(_, value)| Path::new(value.as_str()));
        args::validate_preparation_cache(
            target,
            &[
                Path::new(&args.repo),
                Path::new(&actual_top),
                paths.check_root(),
            ],
        )?;
    }
    if entries
        .get(zodchi_flow_engine::verify::CONFIG)
        .map(|(_, blob)| blob.as_str())
        != policy.pin()["blob"].as_str()
    {
        return fail(INVALID);
    }
    let checks = policy.resolve_named(NamedPhase::Prepare(&ids), &[])?;
    for (check, (role, frozen, test)) in checks.iter().zip(&roles) {
        validate_command(role, &check.cmd, *frozen, *test)?;
    }
    let mut ordered: Vec<_> = checks
        .iter()
        .zip(roles)
        .map(|(check, (role, _, _))| {
            json!({"role": role, "id": check.id, "command": check.cmd, "timeoutSec": check.timeout_sec})
        })
        .collect();
    ordered.sort_by_key(|binding| match binding["role"].as_str() {
        Some("format") => 0,
        Some("static") => 2,
        Some("expectedRed") => 3,
        _ => 1,
    });
    let pin = json!({
        "version": 1,
        "argsSha256": zodchi_flow_engine::input_common::args_digest(request.raw),
        "parent": request.parent,
        "parentTree": parent_tree,
        "policyBlob": policy.pin()["blob"],
        "policyPin": policy.pin(),
        "manifest": manifest,
        "checks": ordered,
    });
    Ok(Admitted { pin, overlay })
}

pub fn admit(request: &Preparation<'_>) -> Result<Value> {
    Ok(admission(request)?.pin)
}

fn run_phases(
    manifest: &Value,
    bindings: &[Value],
    image: &FileImages,
    mut red: Overlay,
    mut prove: impl FnMut(&Overlay) -> Result<String>,
    mut execute: impl FnMut(&Overlay, &str, PhaseInvocation<'_>) -> Result<(Value, Option<Vec<u8>>)>,
) -> Result<PhaseResults> {
    let binding = |id: &str| -> Result<&Value> {
        bindings
            .iter()
            .find(|binding| binding["id"] == id)
            .ok_or_else(|| GatewayError(INVALID_CHECK.into()))
    };
    let frozen = array(&manifest["frozen"])?;
    let mut checks = Vec::new();
    for item in frozen {
        let binding = binding(check_id(&item["checks"]["format"])?)?;
        let path = string(&item["path"])?;
        let tree = prove(&red)?;
        let (result, bytes) = execute(
            &red,
            &tree,
            PhaseInvocation {
                binding,
                number: checks.len() + 1,
                formatted: Some(path),
                test: None,
                marker: None,
            },
        )?;
        red.insert(path.to_string(), bytes.ok_or_else(staging)?);
        checks.push(result);
    }
    let stubbed = stub_overlay(manifest, image, &red)?;
    let mut stub_tree = None;
    let mut fixture_validation = "not run";
    for item in frozen {
        for role in ["compile", "lint", "fixture"] {
            let Some(value) = item["checks"].get(role) else {
                continue;
            };
            let (id, test) = if role == "fixture" {
                (check_id(&value["id"])?, Some(string(&value["test"])?))
            } else {
                (check_id(value)?, None)
            };
            let binding = binding(id)?;
            if stub_tree.is_none() {
                stub_tree = Some(prove(&stubbed)?);
            }
            let (result, _) = execute(
                &stubbed,
                stub_tree.as_deref().unwrap(),
                PhaseInvocation {
                    binding,
                    number: checks.len() + 1,
                    formatted: None,
                    test,
                    marker: None,
                },
            )?;
            checks.push(result);
            if role == "fixture" {
                fixture_validation = "passed";
            }
        }
    }
    let static_binding = binding(check_id(&manifest["static"])?)?;
    let red_tree = prove(&red)?;
    let (result, _) = execute(
        &red,
        &red_tree,
        PhaseInvocation {
            binding: static_binding,
            number: checks.len() + 1,
            formatted: None,
            test: None,
            marker: None,
        },
    )?;
    let tree = result["inputTree"].clone();
    checks.push(result);
    for item in frozen {
        if let Some(value) = item["checks"].get("expectedRed") {
            let (result, _) = execute(
                &red,
                &red_tree,
                PhaseInvocation {
                    binding: binding(check_id(&value["id"])?)?,
                    number: checks.len() + 1,
                    formatted: None,
                    test: Some(string(&value["test"])?),
                    marker: Some(string(&value["marker"])?),
                },
            )?;
            if result["inputTree"] != tree {
                return fail(STAGING);
            }
            checks.push(result);
        }
    }
    Ok(PhaseResults {
        red,
        tree,
        checks,
        fixture_validation,
    })
}

pub fn prepare(request: &Preparation<'_>, journal: &mut Journal) -> Result<Value> {
    let unfinished = journal
        .events()
        .iter()
        .any(|event| event["kind"] == "tests-first execution intent")
        && !journal
            .events()
            .iter()
            .any(|event| event["kind"] == "tests-first prepared");
    if unfinished {
        zodchi_flow_engine::checks::reap_unended(journal)
            .map_err(|_| GatewayError(UNKNOWN.into()))?;
        return fail(UNKNOWN);
    }
    let admitted = admission(request)?;
    let (args, manifest) = args::parse_for_preparation(request.raw).map_err(GatewayError)?;
    let paths = ProjectPaths::new(request.home, request.git)?;
    let (_, plan) = Policy::admit(request.git, request.parent, request.parent, &args, &paths)?
        .ok_or_else(invalid)?;
    let parent_tree = string(&admitted.pin["parentTree"])?;
    let entries = parent_entries(request.git, parent_tree)?;
    let image = parent_image(request.git, &entries)?;
    let alternate = object_directory(request.git)?;
    let format = git_text(request.git, &["rev-parse", "--show-object-format"])?;
    let (pin_digest, replay) = journal_begin(journal, &admitted.pin)?;
    if let Some(receipt) = replay {
        return Ok(receipt);
    }
    let bindings = admitted.pin["checks"].as_array().ok_or_else(invalid)?;
    let journal_dir = journal.dir.clone();
    let PhaseResults {
        red,
        tree,
        checks: results,
        fixture_validation,
    } = run_phases(
        manifest,
        bindings,
        &image,
        admitted.overlay,
        |overlay| overlay_tree(&journal_dir, request, &format, &alternate, &image, overlay),
        |overlay, tree, phase| {
            run_phase(
                request, journal, &paths, &plan, &image, overlay, &format, &alternate, tree, phase,
            )
        },
    )?;
    let mut changes = serde_json::Map::new();
    for (path, bytes) in &red {
        let output = request.git.output(
            &[
                "--no-replace-objects",
                "hash-object",
                "--no-filters",
                "--stdin",
            ],
            &[],
            Some(bytes),
        )?;
        if !output.status.success() {
            return fail(STAGING);
        }
        let blob = String::from_utf8(output.stdout).map_err(|_| staging())?;
        let blob = blob.trim_end_matches(['\r', '\n']);
        if blob.len() != request.parent.len()
            || !blob
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return fail(STAGING);
        }
        let text = std::str::from_utf8(bytes).map_err(|_| staging())?;
        let prior = entries.get(path);
        changes.insert(
            path.clone(),
            json!({
                "prior": prior.map_or("absent", |(_, id)| id.as_str()),
                "blob": blob,
                "mode": prior.map_or("100644", |(mode, _)| mode.as_str()),
                "text": text,
            }),
        );
    }
    let receipt = json!({
        "status": "prepared",
        "parent": request.parent,
        "parentTree": parent_tree,
        "tree": tree,
        "policyBlob": admitted.pin["policyBlob"],
        "argsSha256": admitted.pin["argsSha256"],
        "pinSha256": pin_digest,
        "interface": manifest["interface"]["text"],
        "checks": results,
        "fixtureValidation": fixture_validation,
        "changes": changes,
    });
    finish_receipt(journal, &receipt, &pin_digest)?;
    Ok(receipt)
}
