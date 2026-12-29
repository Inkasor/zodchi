//! The verdict of a check by bsl-analyzer. Its exit code is 0 whatever it finds, so
//! the verdict is read from its output, one JSON object per line.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zodchi_disk::{Kind, Pin, Root};
use zodchi_proc::{End, Limits, Program, Talk};

/// Bytes kept of each stream of this check: a big module gives hundreds of KB of findings.
pub const KEPT: usize = 16 * 1024 * 1024;
/// Faults reported at most.
const REPORTED: usize = 20;
/// The codes that always count: the others are style or need the full configuration. A profile
/// can add those of `zodchi_profile::CODES`.
const CODES: [&str; 2] = ["ParseError", "DuplicateMethodDeclaration"];
/// The file of Community that keeps bsl-analyzer from reading the help of the 1C platform:
/// its cache lies where a sandbox forbids writing, and the counted codes do not need it.
const CONFIG: &str = "bsl-analyzer.toml";
const SETTINGS: &[u8] = b"[platform_help]\nsource = \"none\"\n";

/// One counted fault of a module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// Relative to the project, with forward slashes.
    pub path: String,
    pub code: &'static str,
    /// Counted from 1.
    pub line: u64,
    pub message: String,
}

/// How many faults of each code every module has.
pub type Counts = BTreeMap<(String, &'static str), usize>;

/// Only this exact profile command opts into document pull diagnostics.
pub fn rust_analyzer(program: &str, arguments: &[String]) -> bool {
    program == "rust-analyzer" && arguments.is_empty()
}

/// Whether the check of this command is judged by its output.
pub fn judged(program: &str, arguments: &[String]) -> bool {
    let name = Path::new(program).file_stem().and_then(OsStr::to_str);
    let given = |word: &str| arguments.iter().any(|argument| argument == word);
    name.is_some_and(|name| name.eq_ignore_ascii_case("bsl-analyzer"))
        && given("analyze")
        && given("jsonl")
}

/// The program behind the launcher of a judged check: the launcher asks the network for
/// updates, for which a sandbox stops the whole run.
pub fn application(program: &str, arguments: &[String]) -> Option<&'static str> {
    (program == "bsl-analyzer" && judged(program, arguments)).then_some("bsl-analyzer-app")
}

/// Adds `-c` with the configuration of Community to the arguments of a judged check that
/// name none of their own. The file lies in the folder of the locks and is ready when this
/// returns; an error says why the check cannot be started.
pub fn configure(project: &Path, locks: &Root, arguments: &mut Vec<String>) -> Result<(), String> {
    // The value of -c may be glued to it.
    let own = |argument: &String| {
        argument.starts_with("-c") || argument == "--config" || argument.starts_with("--config=")
    };
    if arguments.iter().any(own) {
        return Ok(());
    }
    let file = prepared(project, locks).map_err(|reason| {
        format!("the configuration file of bsl-analyzer is not ready: {reason}")
    })?;
    arguments.extend(["-c".to_owned(), file]);
    Ok(())
}

/// The absolute path of the configuration file, once it holds its exact bytes.
fn prepared(project: &Path, locks: &Root) -> Result<String, String> {
    let resolved = |path: &Path| {
        zodchi_disk::resolve(path).map_err(|error| format!("{}: {error}", path.display()))
    };
    let folder = locks.path();
    if resolved(folder)?.starts_with(resolved(project)?) {
        let folder = folder.display();
        return Err(format!("its folder {folder} is inside the project"));
    }
    let file = std::path::absolute(folder.join(CONFIG))
        .map_err(|error| format!("{}: {error}", folder.display()))?;
    let Some(text) = file.to_str() else {
        return Err(format!("its path {} is not UTF-8", file.display()));
    };
    // Another run may write the same file meanwhile, so the file itself tells what it holds.
    write(locks)
        .or_else(|fault| {
            let pin = locks.pin(Path::new(CONFIG));
            match pin.and_then(|mut pin| exact(&mut pin)) {
                Ok(true) => Ok(()),
                _ => Err(fault),
            }
        })
        .map_err(|fault| format!("{text}: {fault}"))?;
    Ok(text.to_owned())
}

/// Writes the configuration only when the file is missing or differs.
fn write(root: &Root) -> Result<(), zodchi_disk::Fault> {
    let name = Path::new(CONFIG);
    let unique = RandomState::new().hash_one(name);
    let beside = PathBuf::from(format!(".zodchi-write-{unique:016x}"));
    match root.pin(name) {
        Ok(mut pin) => {
            if exact(&mut pin)? {
                return Ok(());
            }
            let temporary = root.temporary(&beside, SETTINGS, pin.stamp().mode)?;
            temporary.replace(pin).map(drop)
        }
        Err(fault) if fault.kind == Kind::Missing => {
            let temporary = root.temporary(&beside, SETTINGS, 0o644)?;
            match temporary.move_new(name) {
                // A sandbox may let a new file be created but not renamed.
                Err(fault) if fault.kind == Kind::Denied => {
                    root.stage(name, SETTINGS, 0o644).map(drop)
                }
                moved => moved.map(drop),
            }
        }
        Err(fault) => Err(fault),
    }
}

/// Whether the pinned file has exactly the bytes of the configuration.
fn exact(pin: &mut Pin) -> Result<bool, zodchi_disk::Fault> {
    let size = SETTINGS.len() as u64;
    if pin.stamp().size != size {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    pin.read(size, &mut bytes)?;
    Ok(bytes == SETTINGS)
}

/// Whether the path names a 1C module.
pub fn module(path: &str) -> bool {
    let extension = Path::new(path).extension().and_then(OsStr::to_str);
    extension.is_some_and(|extension| {
        extension.eq_ignore_ascii_case("bsl") || extension.eq_ignore_ascii_case("os")
    })
}

/// The arguments to add after an edit; none at all when no module changed and the check
/// is not to be started. An empty list checks the whole project: a comma would split a path.
pub fn narrowed<'a>(changed: impl IntoIterator<Item = &'a str>) -> Option<Vec<String>> {
    let modules: Vec<&str> = changed.into_iter().filter(|path| module(path)).collect();
    if modules.is_empty() {
        return None;
    }
    if modules.iter().any(|path| path.contains(',')) {
        return Some(Vec::new());
    }
    Some(vec![
        "--incremental".to_owned(),
        "--changed-files".to_owned(),
        modules.join(","),
    ])
}

/// Every counted fault of a complete report; an error says why the report proves nothing.
/// `succeeded` tells that the exit code was 0, `root` is the canonical folder of the project,
/// `more` holds the codes that the profile adds.
pub fn faults(
    succeeded: bool,
    output: &[u8],
    root: &str,
    more: &[&'static str],
) -> Result<Vec<Fault>, &'static str> {
    if !succeeded {
        return Err("it did not end with exit code 0");
    }
    let text = std::str::from_utf8(output).map_err(|_| "its output is not UTF-8")?;
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let start = lines.next().map(event).transpose()?;
    // A report that lost its head is cut.
    if start.as_ref().and_then(kind) != Some("start") {
        return Err("its output does not begin with a start event");
    }
    let mut found = Vec::new();
    while let Some(line) = lines.next() {
        let event = event(line)?;
        match kind(&event) {
            Some("file") => file(&event, root, more, &mut found)?,
            Some("done") => {
                if lines.next().is_some() {
                    return Err("its output goes on after the done event");
                }
                let count = |name: &str| event.get(name).and_then(Value::as_u64);
                if count("failed_files") != Some(0) {
                    return Err("it could not analyze every file");
                }
                return match count("total_files") {
                    Some(1..) => Ok(found),
                    _ => Err("it analyzed no file"),
                };
            }
            Some(_) => {}
            None => return Err("an event of its output has no type"),
        }
    }
    Err("its output has no done event")
}

/// How many faults of each code every module has.
pub fn counts(faults: &[Fault]) -> Counts {
    let mut counts = Counts::new();
    for fault in faults {
        let count = counts.entry((fault.path.clone(), fault.code)).or_default();
        *count = usize::saturating_add(*count, 1);
    }
    counts
}

/// The faults of the modules that have more of a code than before the edit.
pub fn added(faults: Vec<Fault>, before: &Counts) -> Vec<Fault> {
    let now = counts(&faults);
    faults
        .into_iter()
        .filter(|fault| {
            let key = (fault.path.clone(), fault.code);
            now.get(&key) > before.get(&key)
        })
        .collect()
}

/// The output of a failed check: one line `path:line message` for each of the first faults.
pub fn report(faults: &[Fault]) -> String {
    let lines: Vec<String> = faults
        .iter()
        .take(REPORTED)
        .map(|fault| {
            let line = format!("{}:{} {}", fault.path, fault.line, fault.message);
            line.replace(char::is_control, " ")
        })
        .collect();
    lines.join("\n")
}

fn event(line: &str) -> Result<Value, &'static str> {
    serde_json::from_str(line).map_err(|_| "a line of its output is not JSON")
}

fn kind(event: &Value) -> Option<&str> {
    event.get("type").and_then(Value::as_str)
}

/// Adds the counted faults of one file event.
fn file(
    event: &Value,
    root: &str,
    more: &[&'static str],
    found: &mut Vec<Fault>,
) -> Result<(), &'static str> {
    const BROKEN: &str = "a file event of its output is incomplete";
    let path = event.get("path").and_then(Value::as_str).ok_or(BROKEN)?;
    let all = event.get("diagnostics").and_then(Value::as_array);
    for one in all.ok_or(BROKEN)? {
        let code = one.get("code").and_then(Value::as_str).ok_or(BROKEN)?;
        let mut counted = CODES.iter().chain(more).copied();
        let Some(code) = counted.find(|counted| *counted == code) else {
            continue;
        };
        let line = one
            .get("start_line")
            .and_then(Value::as_u64)
            .ok_or(BROKEN)?;
        let message = one.get("message").and_then(Value::as_str).ok_or(BROKEN)?;
        found.push(Fault {
            path: relative(path, root),
            code,
            line: line.saturating_add(1),
            message: message.to_owned(),
        });
    }
    Ok(())
}

/// Forward slashes and no verbatim prefix of Windows.
fn plain(path: &str) -> String {
    let path = path.replace('\\', "/");
    if let Some(share) = path.strip_prefix("//?/UNC/") {
        return format!("//{share}");
    }
    path.strip_prefix("//?/").unwrap_or(&path).to_owned()
}

/// The path inside the project; a path outside it stays whole.
fn relative(path: &str, root: &str) -> String {
    let path = plain(path);
    let root = plain(root);
    // Drive and share paths are compared without regard to case.
    let folded = root.get(1..2) == Some(":") || root.starts_with("//");
    let mut rest = path.split('/');
    let inside = root.trim_end_matches('/').split('/').all(|part| {
        rest.next().is_some_and(|name| {
            name == part || folded && name.to_lowercase() == part.to_lowercase()
        })
    });
    let kept = if inside {
        rest.collect::<Vec<_>>().join("/")
    } else {
        path.clone()
    };
    kept.strip_prefix("./").unwrap_or(&kept).to_owned()
}

/// Pull one full report from the absolute local server and arguments approved by the caller.
/// The server gets at most five minutes.
pub fn pull(
    root: &Root,
    executable: &Path,
    arguments: &[String],
    document: &str,
    language: &str,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<Fault>, String> {
    let path = Path::new(document);
    if !executable.is_absolute()
        || plain(&executable.to_string_lossy()).starts_with("//")
        || !executable.is_file()
        || timeout.is_zero()
        || timeout > Duration::from_secs(300)
        || language.trim().is_empty()
        || language.len() > 256
        || document.len() > 32768
        || document.contains('\\')
        || document.split('/').any(|s| matches!(s, "" | "." | ".."))
        || !path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        || cancel.load(Ordering::Acquire)
    {
        return Err("invalid or cancelled local diagnostic session".into());
    }
    let snapshot = || -> Result<_, String> {
        let mut pin = root.pin(path).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        let stamp = pin
            .read(KEPT as u64, &mut bytes)
            .map_err(|e| e.to_string())?;
        if &stamp != pin.stamp() {
            return Err("document changed while reading".into());
        }
        Ok((stamp, String::from_utf8(bytes).map_err(|e| e.to_string())?))
    };
    let before = snapshot()?;
    let absolute = std::path::absolute(root.path().join(path)).map_err(|e| e.to_string())?;
    let name = absolute.to_str().ok_or("non-UTF-8 document path")?;
    let name = if cfg!(windows) {
        plain(name)
    } else {
        name.to_owned()
    };
    if name.starts_with("//") || name.len() > 65536 {
        return Err("expected a local document path".into());
    }
    let mut uri = String::from(if name.starts_with('/') {
        "file://"
    } else {
        "file:///"
    });
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    let removed = crate::host::secrets(std::env::vars_os().map(|(name, _)| name));
    let remove: Vec<&OsStr> = removed.iter().map(|s| s.as_os_str()).collect();
    let args: Vec<&OsStr> = arguments.iter().map(OsStr::new).collect();
    let program = Program {
        path: executable,
        args: &args,
        cwd: root.path(),
        remove: &remove,
        set: &[],
    };
    let limits = Limits {
        time: timeout,
        stdout: KEPT,
        stderr: KEPT,
        queue: KEPT,
    };
    let found = zodchi_proc::talk(program, limits, cancel, |mut io| -> Result<_, String> {
        let mut left = KEPT;
        send(
            &mut io,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "processId":null,"rootUri":null,"capabilities":{"textDocument":{"diagnostic":{}}}
            }}),
        )?;
        let init = response(&mut io, &mut left, 1)?;
        let provider = init.pointer("/capabilities/diagnosticProvider");
        if !provider.is_some_and(|v| v.is_object() || v.as_bool() == Some(true)) {
            return Err("server does not support pull diagnostics".into());
        }
        send(
            &mut io,
            json!({"jsonrpc":"2.0","method":"initialized","params":{}}),
        )?;
        send(
            &mut io,
            json!({"jsonrpc":"2.0","method":"textDocument/didOpen","params":{
                "textDocument":{"uri":uri,"languageId":language,"version":1,"text":before.1}
            }}),
        )?;
        send(
            &mut io,
            json!({"jsonrpc":"2.0","id":2,"method":"textDocument/diagnostic",
            "params":{"textDocument":{"uri":uri}}}),
        )?;
        let result = response(&mut io, &mut left, 2)?;
        let found = diagnostics(&result, document, &uri, &before.1)?;
        send(&mut io, json!({"jsonrpc":"2.0","id":3,"method":"shutdown"}))?;
        if !response(&mut io, &mut left, 3)?.is_null() {
            return Err("invalid shutdown result".into());
        }
        send(&mut io, json!({"jsonrpc":"2.0","method":"exit"}))?;
        if io.line(1).map_err(|e| e.to_string())?.is_some() {
            return Err("unexpected output after shutdown".into());
        }
        let report = io.finish().map_err(|e| e.reason().to_owned())?;
        if report.end != End::Code(0) || report.stdout.omitted != 0 {
            return Err(format!("incomplete diagnostic session: {:?}", report.end));
        }
        Ok(found)
    })
    .map_err(|e| e.reason().to_owned())??;
    if snapshot()? != before || cancel.load(Ordering::Acquire) {
        return Err("stale or cancelled diagnostics".into());
    }
    Ok(found)
}

/// Only six fixed messages are sent. Their variable strings are bounded before construction;
/// JSON escaping takes at most six bytes per input byte.
fn send(io: &mut Talk<'_>, message: Value) -> Result<(), String> {
    let body = serde_json::to_vec(&message).map_err(|e| e.to_string())?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    io.send(header.as_bytes())
        .and_then(|()| io.send(&body))
        .map_err(|e| e.to_string())
}

/// Charge every header and body against the same budget before reading it.
fn response(io: &mut Talk<'_>, left: &mut usize, id: u64) -> Result<Value, String> {
    const BAD: &str = "invalid LSP frame";
    let mut header = Vec::new();
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() >= 8192 {
            return Err(BAD.into());
        }
        *left = left.checked_sub(1).ok_or(BAD)?;
        header.extend(io.exact(1).map_err(|e| e.to_string())?);
    }
    let header = std::str::from_utf8(&header).map_err(|_| BAD)?;
    let mut length = None;
    for line in header.strip_suffix("\r\n\r\n").ok_or(BAD)?.split("\r\n") {
        let (key, value) = line.split_once(':').ok_or(BAD)?;
        if !line.is_ascii() || line.contains(['\r', '\n']) {
            return Err(BAD.into());
        }
        let value = value.trim_matches([' ', '\t']);
        if key.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(BAD.into());
            }
            length = Some(value.parse::<usize>().map_err(|_| BAD)?);
        } else if !key.eq_ignore_ascii_case("Content-Type") {
            return Err(BAD.into());
        }
    }
    let size = length.filter(|n| *n > 0).ok_or(BAD)?;
    *left = left.checked_sub(size).ok_or(BAD)?;
    let bytes = io.exact(size).map_err(|e| e.to_string())?;
    let text = std::str::from_utf8(&bytes).map_err(|_| BAD)?;
    let mut reply: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if reply.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || reply.get("id").and_then(Value::as_u64) != Some(id)
        || reply.as_object().is_none_or(|fields| fields.len() != 3)
    {
        return Err("unexpected JSON-RPC response".into());
    }
    reply
        .get_mut("result")
        .map(Value::take)
        .ok_or_else(|| "missing JSON-RPC result".into())
}

fn diagnostics(result: &Value, path: &str, uri: &str, text: &str) -> Result<Vec<Fault>, String> {
    const BAD: &str = "invalid or stale document diagnostic report";
    if result.get("kind").and_then(Value::as_str) != Some("full")
        || result.get("version").is_some_and(|v| v.as_u64() != Some(1))
        || result.get("uri").is_some_and(|v| v.as_str() != Some(uri))
        || result.get("relatedDocuments").is_some()
    {
        return Err(BAD.into());
    }
    let items = result.get("items").and_then(Value::as_array).ok_or(BAD)?;
    let lengths: Vec<usize> = text
        .split('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s).encode_utf16().count())
        .collect();
    let position = |point: &Value| {
        let line = point.get("line")?.as_u64()?;
        let column = usize::try_from(point.get("character")?.as_u64()?).ok()?;
        (column <= *lengths.get(usize::try_from(line).ok()?)?).then_some((line, column))
    };
    let mut found = Vec::new();
    for item in items {
        let start = item.pointer("/range/start").and_then(position).ok_or(BAD)?;
        let end = item.pointer("/range/end").and_then(position).ok_or(BAD)?;
        let message = item.get("message").and_then(Value::as_str).ok_or(BAD)?;
        let severity = item.get("severity").and_then(Value::as_u64).ok_or(BAD)?;
        if start > end || message.trim().is_empty() || !(1..=4).contains(&severity) {
            return Err(BAD.into());
        }
        if severity == 1 {
            found.push(Fault {
                path: path.to_owned(),
                code: "LSP",
                line: start.0.saturating_add(1),
                message: message.to_owned(),
            });
        }
    }
    Ok(found)
}
