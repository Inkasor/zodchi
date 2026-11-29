//! Native PATH stand-ins for local writer turns and their bounded receipt protocol.

use crate::journal::{is_run_id, Journal};
use serde_json::{json, Value};
use std::{collections::BTreeSet, env, fs, io::{self, Read, Write}, path::{Path, PathBuf}};
use zodchi_core::util::{fail, now_ms, GatewayError, Result};

const BIN: &str = "writer-guard-bin";
const INBOXES: &str = "writer-guard-inboxes";
pub(crate) const DENIAL: &str = "writer tool denied";
const RECEIPT_LIMIT: u64 = 256;

fn plain_tool(name: &str) -> bool {
    name.len() <= 64
        && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'))
}

fn reserved_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "zodchi" || lower.starts_with("zodchi-") || lower.starts_with("zodchi_")
        || (cfg!(windows) && (matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
            || lower.strip_prefix("com").or_else(|| lower.strip_prefix("lpt"))
                .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())))
}

pub(crate) fn blocked_tools(value: Option<&Value>) -> Result<Vec<String>> {
    let Some(value) = value else { return Ok(vec![]) };
    let invalid = || GatewayError(".zodchi/verify.json writerBlockedTools must list up to 16 safe tool basenames without extensions, paths, or reserved names.".into());
    let entries = value.as_array().filter(|entries| entries.len() <= 16).ok_or_else(invalid)?;
    let mut tools = Vec::new();
    for entry in entries {
        let name = entry.as_str().filter(|name| plain_tool(name) && !reserved_tool(name)).ok_or_else(invalid)?;
        let name = if cfg!(windows) { name.to_ascii_lowercase() } else { name.to_owned() };
        if !tools.contains(&name) {
            tools.push(name);
        }
    }
    Ok(tools)
}

pub(crate) fn rule_only_reason(executor: &str, provider: &str, agent: bool, native_host: bool) -> Option<&'static str> {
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
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists
            && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta)) => Ok(()),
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

pub(crate) fn valid_identifier(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn prepare(journal: &Journal, tools: &[String]) -> Result<Value> {
    let executable = env::current_exe()?;
    let executable_name = if cfg!(windows) { executable.file_stem() } else { executable.file_name() };
    if tools.iter().any(|tool| executable_name.and_then(|name| name.to_str()).is_some_and(|name| {
        if cfg!(windows) { name.eq_ignore_ascii_case(tool) } else { name == tool }
    })) {
        return fail("writerBlockedTools collides with the running CLI name.");
    }
    let base = journal.dir.join(BIN);
    owned_directory(&base)?;
    // Copy the installed CLI once per run. Aliases share the private copy when the filesystem supports links.
    let source = base.join(format!(".stand-in{}", env::consts::EXE_SUFFIX));
    if !source.try_exists()? {
        let temporary = base.join(format!(".{}.tmp", identifier()));
        fs::copy(&executable, &temporary)?;
        fs::rename(&temporary, &source)?;
    }
    let token = identifier();
    let bin = bin(journal, &token);
    fs::create_dir(&bin)?;
    for tool in tools {
        let alias = bin.join(format!("{tool}{}", env::consts::EXE_SUFFIX));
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

/// Runs before parsing CLI arguments, reading configuration, or launching any worker.
pub(crate) fn dispatch() -> Option<u8> {
    let executable = env::current_exe().ok()?;
    let bin = executable.parent()?;
    let token = bin.file_name()?.to_str().filter(|id| valid_identifier(id))?;
    let base = bin.parent().filter(|p| p.file_name().is_some_and(|name| name == BIN))?;
    let run = base.parent().filter(|p| p.file_name().and_then(|id| id.to_str()).is_some_and(is_run_id))?;
    let name = if cfg!(windows) { executable.file_stem() } else { executable.file_name() };
    let tool = name?.to_str()?;
    if !plain_tool(tool) || reserved_tool(tool) {
        return None;
    }
    let tool = if cfg!(windows) { tool.to_ascii_lowercase() } else { tool.to_owned() };
    ::std::eprintln!("{tool} is blocked during the writer turn. Flow runs the configured checks after handoff.");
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
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        write!(file, "{}", json!({ "tool": tool, "invokedAtMs": now_ms() as i64 }))?;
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
    let regular = |meta: &fs::Metadata| meta.is_file() && !is_link(meta) && meta.len() <= RECEIPT_LIMIT;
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
    (value.as_object()?.len() == 2 && tools.iter().any(|name| name == tool)
        && (since..=now_ms() as i64).contains(&invoked)).then_some(value)
}

/// Context comes only from pinned intents. Inbox contents supply a bounded invocation ID, tool and time.
pub(crate) fn collect(journal: &mut Journal) -> Result<()> {
    let turns: Vec<_> = journal.events().iter()
        .filter(|event| event["kind"] == "intent" && event["writerBuildGuard"]["mode"] == "native")
        .cloned().collect();
    if turns.is_empty() {
        return Ok(());
    }
    let run = journal.read_value("run.json").ok_or_else(|| GatewayError("The run pin is missing.".into()))?;
    let tools = blocked_tools(run["verificationPlan"].get("writerBlockedTools"))?;
    let mut seen: BTreeSet<_> = journal.events().iter().filter(|event| event["kind"] == DENIAL)
        .filter_map(|event| event["id"].as_str().map(str::to_owned)).collect();
    let mut visited = BTreeSet::new();
    for turn in turns {
        let guard = &turn["writerBuildGuard"];
        let Some(token) = guard["token"].as_str().filter(|token| valid_identifier(token)) else { continue };
        let Some(since) = guard["sinceMs"].as_i64() else { continue };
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
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")).filter(|id| valid_identifier(id)) else { continue };
            if seen.contains(id) {
                continue;
            }
            let Some(receipt) = read_receipt(&entry.path(), &tools, since) else { continue };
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
    fn writer_tool_policy_normalizes_and_rejects_unsafe_names() {
        let list = json!(["cargo", "CARGO", "cargo", "clang++"]);
        let tools = blocked_tools(Some(&list)).unwrap();
        if cfg!(windows) {
            assert_eq!(tools, ["cargo", "clang++"]);
        } else {
            assert_eq!(tools, ["cargo", "CARGO", "clang++"]);
        }
        for name in ["", "cargo.exe", "../cargo", "bin\\cargo", "cargo --version", "-cargo", "ZODCHI", "zodchi-server"] {
            assert!(blocked_tools(Some(&json!([name]))).is_err(), "{name}");
        }
        assert!(blocked_tools(None).unwrap().is_empty());
    }

    #[test]
    fn unsupported_writer_routes_have_explicit_reasons() {
        assert_eq!(rule_only_reason("server", "codex", false, true), Some("writer has no shell"));
        assert_eq!(rule_only_reason("server", "codex", true, true), Some("executor does not support native writer stand-ins"));
        assert_eq!(rule_only_reason("local-gateway", "codex", true, false), Some("host does not support native writer stand-ins"));
        assert_eq!(rule_only_reason("local-gateway", "codex", true, true), None);
    }
}
