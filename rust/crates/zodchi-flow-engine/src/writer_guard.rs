//! Native PATH stand-ins for local writer turns and their bounded receipt protocol.

use crate::{
    cleanup::{checked, entries},
    journal::{is_run_id, Journal},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use zodchi_core::util::{fail, now_ms, GatewayError, Result};

pub(crate) const BIN: &str = "writer-guard-bin";
const INBOXES: &str = "writer-guard-inboxes";
pub(crate) const DENIAL: &str = "writer tool denied";
const RECEIPT_LIMIT: u64 = 256;

fn plain_tool(name: &str) -> bool {
    name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'))
}

fn reserved_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "zodchi"
        || lower.starts_with("zodchi-")
        || lower.starts_with("zodchi_")
        || (cfg!(windows)
            && (matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
                || lower
                    .strip_prefix("com")
                    .or_else(|| lower.strip_prefix("lpt"))
                    .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())))
}

pub(crate) fn blocked_tools(value: Option<&Value>) -> Result<Vec<String>> {
    let Some(value) = value else {
        return Ok(vec![]);
    };
    let invalid = || {
        GatewayError(".zodchi/verify.json writerBlockedTools must list up to 16 safe tool basenames without extensions, paths, or reserved names.".into())
    };
    let entries = value
        .as_array()
        .filter(|entries| entries.len() <= 16)
        .ok_or_else(invalid)?;
    let mut tools = Vec::new();
    for entry in entries {
        let name = entry
            .as_str()
            .filter(|name| plain_tool(name) && !reserved_tool(name))
            .ok_or_else(invalid)?;
        let name = if cfg!(windows) {
            name.to_ascii_lowercase()
        } else {
            name.to_owned()
        };
        if !tools.contains(&name) {
            tools.push(name);
        }
    }
    Ok(tools)
}

pub(crate) fn rule_only_reason(
    executor: &str,
    provider: &str,
    agent: bool,
    native_host: bool,
) -> Option<&'static str> {
    if !agent {
        Some("writer has no shell")
    } else if executor != "local-gateway" || provider != "codex" {
        Some("executor does not support native writer stand-ins")
    } else if !native_host {
        Some("host does not support native writer stand-ins")
    } else {
        None
    }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn owned_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if error.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) =>
        {
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn bin(journal: &Journal, token: &str) -> PathBuf {
    journal.dir.join(BIN).join(token)
}

pub(crate) fn inbox(journal: &Journal, token: &str) -> PathBuf {
    journal.dir.join(INBOXES).join(token)
}

pub(crate) fn check_prepared(journal: &Journal, token: &str) -> Result<()> {
    for directory in [bin(journal, token), inbox(journal, token)] {
        if !fs::symlink_metadata(directory).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) {
            return fail("The prepared writer tool directory or receipt inbox is unavailable.");
        }
    }
    Ok(())
}

fn identifier() -> String {
    format!("{:032x}", rand::random::<u128>())
}

fn executable_file(name: &str) -> String {
    format!("{name}{}", env::consts::EXE_SUFFIX)
}

pub(crate) fn valid_identifier(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn prepare(journal: &mut Journal, tools: &[String]) -> Result<Value> {
    prepare_with_linker(journal, tools, &|from, to| fs::hard_link(from, to))
}

fn prepare_with_linker(
    journal: &mut Journal,
    tools: &[String],
    linker: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Value> {
    prepare_with_executable(journal, tools, linker, &env::current_exe()?)
}

fn prepare_with_executable(
    journal: &mut Journal,
    tools: &[String],
    linker: &dyn Fn(&Path, &Path) -> io::Result<()>,
    executable: &Path,
) -> Result<Value> {
    let executable_name = if cfg!(windows) {
        executable.file_stem()
    } else {
        executable.file_name()
    };
    if tools.iter().any(|tool| {
        executable_name
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case(tool)
                } else {
                    name == tool
                }
            })
    }) {
        return fail("writerBlockedTools collides with the running CLI name.");
    }
    let base = journal.dir.join(BIN);
    owned_directory(&base)?;
    let source = base.join(executable_file(".stand-in"));
    if !source.try_exists()? {
        let temporary = base.join(format!(".{}.tmp", identifier()));
        if linker(executable, &temporary).is_err() {
            if let Err(error) = link_cached(journal, executable, &temporary, linker) {
                let bytes = fs::copy(executable, &temporary)?;
                journal.append(json!({"kind":"writer guard", "action":"stand-in copied", "reason":error.to_string(), "bytes":bytes}))?;
            }
        }
        fs::rename(&temporary, &source)?;
    }
    let token = identifier();
    let bin = bin(journal, &token);
    fs::create_dir(&bin)?;
    for tool in tools {
        let alias = bin.join(executable_file(tool));
        if fs::hard_link(&source, &alias).is_err() {
            fs::copy(&source, &alias)?;
        }
    }
    owned_directory(&journal.dir.join(INBOXES))?;
    let inbox = inbox(journal, &token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&inbox)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&inbox)?;
    Ok(json!({ "mode": "native", "token": token, "sinceMs": now_ms() as i64 }))
}

fn link_cached(
    journal: &Journal,
    executable: &Path,
    temporary: &Path,
    linker: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let metadata = fs::metadata(executable)?;
    let modified = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let mut prefix = Vec::new();
    fs::File::open(executable)?
        .take(1024 * 1024)
        .read_to_end(&mut prefix)?;
    let digest = Sha256::digest(&prefix);
    let key = format!(
        "{}-{}-{}-{digest:x}",
        metadata.len(),
        modified.as_secs(),
        modified.subsec_nanos()
    );
    let home = journal
        .dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("Journal home has no parent"))?;
    let cache = home.join("zodchi-stand-in-cache");
    fs::create_dir_all(&cache)?;
    let entry = cache.join(executable_file(&key));
    if !entry.try_exists()? {
        // Probe cache-to-run linking before copying a potentially large executable.
        let probe = cache.join(format!(".{}.probe", identifier()));
        fs::write(&probe, [])?;
        let linked = linker(&probe, temporary);
        let _ = fs::remove_file(&probe);
        linked?;
        fs::remove_file(temporary)?;
        let staging = cache.join(format!(".{}.tmp", identifier()));
        let result = (|| {
            fs::copy(executable, &staging)?;
            if let Err(error) = fs::hard_link(&staging, &entry) {
                if !entry.is_file() {
                    return Err(error);
                }
            }
            fs::remove_file(&staging)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result?;
    }
    if let Ok(file) = fs::File::open(&entry) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    linker(&entry, temporary)
}

fn native_intent(event: &Value) -> bool {
    event["kind"] == "intent" && event["writerBuildGuard"]["mode"] == "native"
}

type FileId = (u64, u64);

// The length and link count refer to the same file identity on each supported host.
#[cfg(unix)]
fn file_id(_path: &Path, meta: &fs::Metadata) -> io::Result<(FileId, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok(((meta.dev(), meta.ino()), meta.nlink(), meta.len()))
}

#[cfg(windows)]
fn file_id(path: &Path, _meta: &fs::Metadata) -> io::Result<(FileId, u64, u64)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

    #[repr(C)]
    struct FileInfo {
        attributes: u32,
        created: [u32; 2],
        accessed: [u32; 2],
        written: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut FileInfo) -> i32;
    }

    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    let mut info = std::mem::MaybeUninit::<FileInfo>::uninit();
    // The file owns the handle and the API initializes the output on success.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    if info.attributes & (0x400 | 0x10) != 0 {
        // Reparse point or directory.
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected an ordinary writer stand-in",
        ));
    }
    let index = (u64::from(info.index_high) << 32) | u64::from(info.index_low);
    let bytes = (u64::from(info.size_high) << 32) | u64::from(info.size_low);
    Ok((
        (u64::from(info.volume), index),
        u64::from(info.links),
        bytes,
    ))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_path: &Path, _meta: &fs::Metadata) -> io::Result<(FileId, u64, u64)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Cannot identify writer stand-ins on this platform",
    ))
}

fn stand_in_info(path: &Path) -> Result<(FileId, u64, u64)> {
    let Some(meta) = checked(path)?.filter(|meta| meta.is_file()) else {
        return fail(format!(
            "Expected a regular writer stand-in: {}",
            path.display()
        ));
    };
    file_id(path, &meta).map_err(|error| {
        GatewayError(format!(
            "Cannot inspect writer stand-in {}: {error}",
            path.display()
        ))
    })
}

pub(crate) struct Scratch {
    files: Vec<(PathBuf, FileId)>,
    dirs: Vec<PathBuf>,
    pub(crate) bytes: u64,
}

impl Scratch {
    pub(crate) fn scan(base: &Path, tools_pin: Option<&Value>) -> Result<Option<Self>> {
        let Some(meta) = checked(base)? else {
            return Ok(None);
        };
        let tools = blocked_tools(tools_pin)?;
        if !meta.is_dir() || tools.is_empty() {
            return fail(format!(
                "Cannot establish writer stand-in directory ownership: {}",
                base.display()
            ));
        }
        let aliases: BTreeSet<_> = tools.iter().map(|tool| executable_file(tool)).collect();
        let source = base.join(executable_file(".stand-in"));
        let mut dirs = Vec::new();
        let mut paths = Vec::new();
        // Preparation copies the CLI and creates aliases before the native intent is recorded.
        for entry in entries(base)? {
            if entry == source {
                continue;
            }
            let name = entry.file_name().and_then(|name| name.to_str());
            let temporary_id = name
                .and_then(|name| name.strip_prefix('.'))
                .and_then(|name| name.strip_suffix(".tmp"));
            if temporary_id.is_some_and(valid_identifier) {
                paths.push(entry);
                continue;
            }
            if !name.is_some_and(valid_identifier) {
                return fail(format!(
                    "Unexpected writer stand-in entry: {}",
                    entry.display()
                ));
            }
            for alias in entries(&entry)? {
                if !alias
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| aliases.contains(name))
                {
                    return fail(format!(
                        "Unexpected writer stand-in alias: {}",
                        alias.display()
                    ));
                }
                paths.push(alias);
            }
            dirs.push(entry);
        }
        // Missing aliases and source files are valid after a partial removal.
        if checked(&source)?.is_some() {
            paths.push(source);
        }
        dirs.push(base.to_owned());

        let mut groups = BTreeMap::new();
        let mut files = Vec::new();
        for path in paths {
            let (id, links, bytes) = stand_in_info(&path)?;
            let group = groups.entry(id).or_insert((links, bytes, 0u64));
            group.2 += 1;
            files.push((path, id));
        }
        // A file with a hard link elsewhere will still occupy space after cleanup.
        let bytes = groups
            .into_values()
            .filter(|(links, _, planned)| links == planned)
            .map(|(_, bytes, _)| bytes)
            .fold(0, u64::saturating_add);
        Ok(Some(Self { files, dirs, bytes }))
    }

    pub(crate) fn remove(self, freed: &mut u64) -> Result<()> {
        for (path, expected) in self.files {
            let (id, links, bytes) = stand_in_info(&path)?;
            if id != expected {
                return fail(format!(
                    "Writer stand-in changed before removal: {}",
                    path.display()
                ));
            }
            fs::remove_file(&path).map_err(|error| {
                GatewayError(format!(
                    "Cannot remove writer stand-in {}: {error}",
                    path.display()
                ))
            })?;
            if links == 1 {
                *freed = freed.saturating_add(bytes);
            }
        }
        for dir in self.dirs {
            if !checked(&dir)?.is_some_and(|meta| meta.is_dir()) {
                return fail(format!(
                    "Expected a writer stand-in directory: {}",
                    dir.display()
                ));
            }
            fs::remove_dir(&dir).map_err(|error| {
                GatewayError(format!(
                    "Cannot remove writer stand-in directory {}: {error}",
                    dir.display()
                ))
            })?;
        }
        Ok(())
    }
}

/// Runs before parsing CLI arguments, reading configuration, or launching any worker.
pub(crate) fn dispatch() -> Option<u8> {
    let executable = env::current_exe().ok()?;
    let bin = executable.parent()?;
    let token = bin
        .file_name()?
        .to_str()
        .filter(|id| valid_identifier(id))?;
    let base = bin
        .parent()
        .filter(|p| p.file_name().is_some_and(|name| name == BIN))?;
    let run = base.parent().filter(|p| {
        p.file_name()
            .and_then(|id| id.to_str())
            .is_some_and(is_run_id)
    })?;
    let name = if cfg!(windows) {
        executable.file_stem()
    } else {
        executable.file_name()
    };
    let tool = name?.to_str()?;
    if !plain_tool(tool) || reserved_tool(tool) {
        return None;
    }
    let tool = if cfg!(windows) {
        tool.to_ascii_lowercase()
    } else {
        tool.to_owned()
    };
    ::std::eprintln!(
        "{tool} is blocked during the writer turn. Flow runs the configured checks after handoff."
    );
    if write_receipt(&run.join(INBOXES).join(token), &tool).is_err() {
        ::std::eprintln!("The writer tool denial receipt could not be recorded.");
    }
    Some(126)
}

fn write_receipt(inbox: &Path, tool: &str) -> Result<()> {
    if !fs::symlink_metadata(inbox).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) {
        return fail("Writer tool receipt inbox is unavailable.");
    }
    let id = identifier();
    let temporary = inbox.join(format!(".{id}.tmp"));
    let result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        write!(
            file,
            "{}",
            json!({ "tool": tool, "invokedAtMs": now_ms() as i64 })
        )?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, inbox.join(format!("{id}.json")))?;
        #[cfg(unix)]
        fs::File::open(inbox)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(Into::into)
}

fn read_receipt(path: &Path, tools: &[String], since: i64) -> Option<Value> {
    let regular =
        |meta: &fs::Metadata| meta.is_file() && !is_link(meta) && meta.len() <= RECEIPT_LIMIT;
    if !regular(&fs::symlink_metadata(path).ok()?) {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).ok()?;
    if !regular(&file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(RECEIPT_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > RECEIPT_LIMIT {
        return None;
    }
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let tool = value["tool"].as_str()?;
    let invoked = value["invokedAtMs"].as_i64()?;
    (value.as_object()?.len() == 2
        && tools.iter().any(|name| name == tool)
        && (since..=now_ms() as i64).contains(&invoked))
    .then_some(value)
}

/// Context comes only from pinned intents. Inbox contents supply a bounded invocation ID, tool and time.
pub(crate) fn collect(journal: &mut Journal) -> Result<()> {
    let turns: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| native_intent(event))
        .cloned()
        .collect();
    if turns.is_empty() {
        return Ok(());
    }
    let run = journal
        .read_value("run.json")
        .ok_or_else(|| GatewayError("The run pin is missing.".into()))?;
    let tools = blocked_tools(run["verificationPlan"].get("writerBlockedTools"))?;
    let mut seen: BTreeSet<_> = journal
        .events()
        .iter()
        .filter(|event| event["kind"] == DENIAL)
        .filter_map(|event| event["id"].as_str().map(str::to_owned))
        .collect();
    let mut visited = BTreeSet::new();
    for turn in turns {
        let guard = &turn["writerBuildGuard"];
        let Some(token) = guard["token"]
            .as_str()
            .filter(|token| valid_identifier(token))
        else {
            continue;
        };
        let Some(since) = guard["sinceMs"].as_i64() else {
            continue;
        };
        if !visited.insert(token.to_owned()) {
            continue;
        }
        let inbox = inbox(journal, token);
        if !fs::symlink_metadata(&inbox).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) {
            continue;
        }
        for entry in fs::read_dir(inbox)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
                .filter(|id| valid_identifier(id))
            else {
                continue;
            };
            if seen.contains(id) {
                continue;
            }
            let Some(receipt) = read_receipt(&entry.path(), &tools, since) else {
                continue;
            };
            journal.append(json!({
                "kind": DENIAL, "id": id, "runId": journal.dir.file_name().and_then(|name| name.to_str()),
                "step": turn["step"], "round": turn["round"], "attempt": turn["attempt"],
                "tool": receipt["tool"], "invokedAtMs": receipt["invokedAtMs"],
            }))?;
            seen.insert(id.to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stand_ins_link_and_fall_back_to_shared_cache_or_copy() {
        let root = env::temp_dir().join(format!("writer-guard-test-{}", identifier()));
        let home = root.join("journals");
        fs::create_dir_all(&home).unwrap();
        let make =
            |id: &str| Journal::create(&home, id, &json!({"workflow":"code-package"})).unwrap();
        let tools = vec!["cargo".to_owned()];
        let mut first = make("guard-first");
        let executable = root.join(executable_file("fixture-cli"));
        fs::write(&executable, b"fixture executable").unwrap();
        prepare_with_executable(
            &mut first,
            &tools,
            &|from, to| fs::hard_link(from, to),
            &executable,
        )
        .unwrap();
        let source = first.dir.join(BIN).join(executable_file(".stand-in"));
        assert_eq!(
            stand_in_info(&source).unwrap().0,
            stand_in_info(&executable).unwrap().0
        );
        assert!(!first
            .events()
            .iter()
            .any(|event| event["action"] == "stand-in copied"));
        let source_fails = |from: &Path, to: &Path| {
            if from == executable {
                Err(io::Error::other("source link unavailable"))
            } else {
                fs::hard_link(from, to)
            }
        };
        let mut permissions = fs::metadata(&executable).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&executable, permissions).unwrap();
        let mut second = make("guard-second");
        let mut third = make("guard-third");
        prepare_with_executable(&mut second, &tools, &source_fails, &executable).unwrap();
        prepare_with_executable(&mut third, &tools, &source_fails, &executable).unwrap();
        let second_path = second.dir.join(BIN).join(executable_file(".stand-in"));
        let third_path = third.dir.join(BIN).join(executable_file(".stand-in"));
        assert_eq!(
            stand_in_info(&second_path).unwrap().0,
            stand_in_info(&third_path).unwrap().0
        );
        assert_eq!(
            fs::read_dir(root.join("zodchi-stand-in-cache"))
                .unwrap()
                .count(),
            1
        );
        assert!(!third
            .events()
            .iter()
            .any(|event| event["action"] == "stand-in copied"));
        let mut fourth = make("guard-fourth");
        prepare_with_executable(
            &mut fourth,
            &tools,
            &|_, _| Err(io::Error::other("link unavailable")),
            &executable,
        )
        .unwrap();
        let rows: Vec<_> = fourth
            .events()
            .iter()
            .filter(|event| event["action"] == "stand-in copied")
            .collect();
        assert_eq!(rows.len(), 1);
        assert!(rows[0]["reason"]
            .as_str()
            .unwrap()
            .contains("link unavailable"));
        assert_eq!(
            rows[0]["bytes"].as_u64(),
            Some(fs::metadata(&executable).unwrap().len())
        );
        // The cache copy inherited read-only permissions; reset them before cleanup.
        let writable = |path: &Path| {
            let mut permissions = fs::metadata(path).unwrap().permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                permissions.set_mode(0o600);
            }
            // Windows has only the read-only flag; this is the intended reset there.
            #[cfg(windows)]
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions).unwrap();
        };
        writable(&executable);
        writable(&second_path);
        writable(&fourth.dir.join(BIN).join(executable_file(".stand-in")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_tool_policy_normalizes_and_rejects_unsafe_names() {
        let list = json!(["cargo", "CARGO", "cargo", "clang++"]);
        let tools = blocked_tools(Some(&list)).unwrap();
        if cfg!(windows) {
            assert_eq!(tools, ["cargo", "clang++"]);
        } else {
            assert_eq!(tools, ["cargo", "CARGO", "clang++"]);
        }
        for name in [
            "",
            "cargo.exe",
            "../cargo",
            "bin\\cargo",
            "cargo --version",
            "-cargo",
            "ZODCHI",
            "zodchi-server",
        ] {
            assert!(blocked_tools(Some(&json!([name]))).is_err(), "{name}");
        }
        assert!(blocked_tools(None).unwrap().is_empty());
    }

    #[test]
    fn unsupported_writer_routes_have_explicit_reasons() {
        assert_eq!(
            rule_only_reason("server", "codex", false, true),
            Some("writer has no shell")
        );
        assert_eq!(
            rule_only_reason("server", "codex", true, true),
            Some("executor does not support native writer stand-ins")
        );
        assert_eq!(
            rule_only_reason("local-gateway", "codex", true, false),
            Some("host does not support native writer stand-ins")
        );
        assert_eq!(rule_only_reason("local-gateway", "codex", true, true), None);
    }
}
