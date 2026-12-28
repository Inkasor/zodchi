use crate::{client, failure, TOTAL_LIMIT};
use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
    str,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use zodchi_contract::{Client, Failure, FailureKind as K, Request};
use zodchi_disk::Root;
use zodchi_proc::{self as proc, End, Limits, Program};

const AUTH_LIMIT: usize = 1_048_576;
const WEB_TOOLS: &str = "WebSearch,WebFetch";
const PLAIN: &str = "You answer one request using the text and images provided. You have no tools or workspace access. Follow the requested answer format.";
const WEB: &str = "You answer one request using the text and images provided. Your only tools are WebSearch and WebFetch. You have no workspace access. Follow the requested answer format.";

pub fn arguments(request: &Request) -> Result<Vec<String>, Failure> {
    let p = request.parts();
    if p.fast {
        return Err(failure(K::Unsupported));
    }
    let settings=serde_json::json!({"disableAllHooks":true,"fastMode":false,"modelSettings":{(p.model.clone()):{"autoCompactWindow":request.window}}}).to_string();
    let mut args = vec!["-p", "--model", p.model.as_str()];
    if let Some(effort) = p.effort.as_deref() {
        args.extend(["--effort", effort]);
    }
    args.extend([
        "--output-format",
        "stream-json",
        "--tools",
        if p.web { WEB_TOOLS } else { "" },
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--safe-mode",
        "--settings",
        settings.as_str(),
        "--system-prompt",
        if p.web { WEB } else { PLAIN },
    ]);
    if p.web {
        args.extend(["--allowedTools", WEB_TOOLS]);
    }
    args.extend([
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]);
    if let Some(schema) = &p.schema {
        args.extend(["--json-schema", schema.text()]);
    }
    let units = args.iter().fold(0_usize, |total, arg| {
        total.saturating_add(arg.encode_utf16().count())
    });
    if units > 30_000 {
        return Err(failure(K::Unsupported));
    }
    Ok(args.into_iter().map(String::from).collect())
}

fn remove_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    if name == "CLAUDE_CODE_OAUTH_TOKEN" {
        return false;
    }
    matches!(name.as_str(), "CLAUDECODE" | "CLAUDE_CODE_ENTRYPOINT")
        || [
            "ANTHROPIC_",
            "CLAUDE_CODE_USE_",
            "AWS_BEARER_TOKEN",
            "ZODCHI_FLOW_",
        ]
        .into_iter()
        .any(|prefix| name.starts_with(prefix))
        || ["API_KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD"]
            .into_iter()
            .any(|part| name.contains(part))
}

pub fn environment(names: &[OsString]) -> (Vec<OsString>, Vec<(OsString, OsString)>) {
    let remove = names.iter().filter(|n| remove_name(n)).cloned().collect();
    let set = [
        "DISABLE_TELEMETRY",
        "DISABLE_ERROR_REPORTING",
        "DISABLE_AUTOUPDATER",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "CLAUDE_CODE_DISABLE_FAST_MODE",
    ]
    .into_iter()
    .map(|name| (OsString::from(name), OsString::from("1")))
    .collect();
    (remove, set)
}

pub fn subscription(bytes: &[u8]) -> Result<(), Failure> {
    if bytes.len() > AUTH_LIMIT {
        return Err(failure(K::Auth));
    }
    let text = str::from_utf8(bytes).map_err(|_| failure(K::Auth))?;
    let value = zodchi_json::parse(text, AUTH_LIMIT).map_err(|_| failure(K::Auth))?;
    if value.get("loggedIn").and_then(|v| v.as_bool()) == Some(true)
        && value.get("authMethod").and_then(|v| v.as_str()) == Some("claude.ai")
        && value
            .get("apiProvider")
            .is_none_or(|v| v.as_str() == Some("firstParty"))
    {
        Ok(())
    } else {
        Err(failure(K::Auth))
    }
}

fn cancelled(cancel: &AtomicBool) -> Result<(), Failure> {
    if cancel.load(Ordering::Acquire) {
        Err(failure(K::Cancelled))
    } else {
        Ok(())
    }
}

fn launch_failure(fault: proc::Fault, cancel: &AtomicBool) -> Failure {
    if cancel.load(Ordering::Acquire) {
        failure(K::Cancelled)
    } else if fault.kind() == proc::Kind::Missing {
        failure(K::Missing)
    } else {
        failure(K::Interrupted)
    }
}

pub fn session<T>(
    exe: &Path,
    cwd: &Root,
    first: &Request,
    cancel: &AtomicBool,
    body: impl FnOnce(&mut dyn Client) -> T,
) -> Result<T, Failure> {
    cancelled(cancel)?;
    let arguments = arguments(first)?;
    let names: Vec<_> = env::vars_os().map(|(name, _)| name).collect();
    let (remove, set) = environment(&names);
    let remove: Vec<_> = remove.iter().map(|n| n.as_os_str()).collect();
    let set: Vec<_> = set
        .iter()
        .map(|(name, value)| (name.as_os_str(), value.as_os_str()))
        .collect();
    let auth = ["auth", "status", "--json"].map(OsStr::new);
    let program = Program {
        path: exe,
        args: &auth,
        cwd: cwd.path(),
        remove: &remove,
        set: &set,
    };
    let limits = Limits {
        time: Duration::from_secs(10),
        stdout: AUTH_LIMIT,
        stderr: 65_536,
        queue: 67_108_864,
    };
    cancelled(cancel)?;
    let report = proc::run(program, limits, Vec::new(), cancel)
        .map_err(|fault| launch_failure(fault, cancel))?;
    cancelled(cancel)?;
    match report.end {
        End::Cancelled => return Err(failure(K::Cancelled)),
        End::TimedOut => return Err(failure(K::Timeout)),
        End::Code(0) if report.stdout.omitted == 0 => subscription(&report.stdout.bytes)?,
        _ => return Err(failure(K::Auth)),
    }
    let args: Vec<_> = arguments.iter().map(OsStr::new).collect();
    let program = Program {
        path: exe,
        args: &args,
        cwd: cwd.path(),
        remove: &remove,
        set: &set,
    };
    let limits = Limits {
        time: Duration::MAX,
        stdout: TOTAL_LIMIT,
        ..limits
    };
    cancelled(cancel)?;
    proc::talk(program, limits, cancel, |mut wire| {
        wire.tick(Duration::from_millis(50));
        let result = {
            let mut conversation = client(&mut wire, first);
            body(&mut conversation)
        };
        // A late exit cannot invalidate an answer already delivered.
        let _ = wire.finish();
        result
    })
    .map_err(|fault| launch_failure(fault, cancel))
}
