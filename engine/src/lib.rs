use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

mod journal;
mod ports;
mod run;

pub const PROOF_BUILD: &[&str] = &[
    "build",
    "--locked",
    "--offline",
    "--bins",
    "--manifest-path",
    "engine/Cargo.toml",
    "--target-dir",
    "target",
];

pub use journal::checksum;
pub use ports::{Commit, Files, Opened};
pub use run::{
    apply_gate_stage, decode_gate_snapshot, prepare_formatted_gate_stage, prepare_gate_snapshot,
    prepare_gate_stage, read_trial_inputs, trial_verdict, GateSnapshot, GateTree, ProposedCases,
    TrialInput,
};

pub fn content_sensitive_key(key: &str, request: &str) -> String {
    format!("v2:{}:{key}", checksum(request.as_bytes()))
}

const WEB_ROLE: &str = r#"{"kind":"text","mode":"expert","sandbox":"read-only","webSearch":true}"#;

const PLAN_ROLE: &str = r#"{"kind":"text","mode":"expert","fast":false}"#;

const WRITER_ROLE: &str = r#"{"kind":"text","mode":"expert"}"#;

const WORKFLOWS: &str = r#"{"resolve":["workflow","FILE","PRESET","PROCESS","ROLE"],"shared":["web","project","dispatch"],"fallback":"shared","fast":false}"#;

const VERIFY: &str = r#"{"local":["node","scripts/gate.mjs","verify"],"release":["pwsh","-File","scripts/verify.ps1"],"needsTrustedCheckout":true,"modelCalls":0}"#;

const PRIVACY: &str = r#"{"gateway":{"storesPrompts":true,"storesAttachments":true,"externalModelCalls":true,"retentionGuaranteed":false}}"#;

struct Cap {
    via: &'static str,
    args: &'static [&'static str],
    about: &'static str,
}

const CAPS: &[Cap] = &[
    Cap {
        via: "wrapper",
        args: &["project", "guide", "[PROFILE]"],
        about: "start here for version, roles, checks, recent work and next action. No project checks or model calls.",
    },
    Cap {
        via: "wrapper",
        args: &["project", "skills", "sync", "codex|claude"],
        about: "refresh an enabled local Zodchi skill for this user and verify the installed files",
    },
    Cap {
        via: "wrapper",
        args: &["onboard"],
        about: "inspect a project and suggest a first task without executing project code",
    },
    Cap {
        via: "wrapper",
        args: &["recommend"],
        about: "find tracked profiles or propose drafts",
    },
    Cap {
        via: "wrapper",
        args: &["doctor", "draft", "NAME"],
        about: "check tools for the named draft without running project checks",
    },
    Cap {
        via: "wrapper",
        args: &["project", "preset"],
        about: "show the source, model and effort for each role",
    },
    Cap {
        via: "wrapper",
        args: &[
            "project",
            "work",
            "PROFILE|auto",
            "GOAL",
            "--prove",
            "CHECK",
            "[--review]",
            "--trust-here",
        ],
        about: "GOAL is a file. Use a tracked profile in a trusted project. A green baseline requires --regression instead of --prove CHECK.",
    },
    Cap {
        via: "wrapper",
        args: &["project", "history", "[UUID]"],
        about: "inspect a session or recent runs offline; a unique eight-digit hex prefix also works for history",
    },
    Cap {
        via: "wrapper",
        args: &["project", "history", "UUID", "--patch"],
        about: "read checked edits locally by UUID or its unique eight-digit hex prefix (contains code)",
    },
    Cap {
        via: "wrapper",
        args: &["SAME_ARGS", "--resume", "UUID"],
        about: "exact resume of run UUID; repeat the original project work arguments",
    },
    Cap {
        via: "wrapper",
        args: &["SAME_ARGS", "--resume", "UUID", "--commit"],
        about: "explicit transfer of run UUID; approved saved checks only",
    },
    Cap {
        via: "native",
        args: &["capabilities", "[json]"],
        about: "lists commands; json gives the machine-readable form",
    },
    // These compatible modes have different acceptance rules from project work.
    Cap {
        via: "wrapper",
        args: &["project", "check", "PROFILE"],
        about: "run trusted checks in a separate clone without a model",
    },
    Cap {
        via: "wrapper",
        args: &["project", "apply", "PROFILE", "PATCH"],
        about: "check a supplied patch in a clone without a model",
    },
    Cap {
        via: "wrapper",
        args: &["project", "run", "PROFILE", "GOAL", "--save-patch", "OUT"],
        about: "ask a single author and save a verified patch",
    },
    Cap {
        via: "wrapper",
        args: &["project", "staged", "PROFILE", "GOAL"],
        about: "legacy workflow with independent review on every task",
    },
    Cap {
        via: "wrapper",
        args: &["marketing", "build", "PLAN.json", "NEW_FOLDER"],
        about: "build slides, speaker notes and YouTube chapters",
    },
    Cap {
        via: "native",
        args: &["asset-match", "CHOSEN", "AVAILABLE"],
        about: "compares hashes of two manifest files; prints ok, fail or skip per chosen id",
    },
    Cap {
        via: "native",
        args: &["research", "SCOPE", "CALLER", "LEVEL", "QUESTION_FILE"],
        about: "run an engine research task through the gateway",
    },
];

const INTERNAL: &[&str] = &["start working", "status", "resume last"];

pub struct ProcessOutput {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub trait Process {
    fn start(
        &self,
        program: &std::ffi::OsStr,
        args: &[&std::ffi::OsStr],
    ) -> std::io::Result<ProcessOutput>;

    /// The formatter caller must supply a trusted implementation. The `rustfmt`
    /// token denotes an operator-approved executable, not a workspace PATH lookup.
    /// Execute directly without a shell, with the supplied stdin and only captured
    /// stdout and stderr. Prevent workspace writes, including by descendants, and
    /// do not use untrusted project configuration. Refuse if this cannot be guaranteed.
    fn start_input(
        &self,
        _program: &OsStr,
        _args: &[&OsStr],
        _input: &[u8],
    ) -> io::Result<ProcessOutput> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn gateway(&self) -> Option<OsString>;
}

pub fn start_gateway(
    process: &dyn Process,
    program: &std::ffi::OsStr,
    args: &[&std::ffi::OsStr],
    prompt: &std::path::Path,
    role: Option<&std::path::Path>,
    mut remove: impl FnMut(&std::path::Path) -> std::io::Result<()>,
) -> Result<String, String> {
    let Ok(output) = process.start(program, args) else {
        if let Some(path) = role {
            let _ = remove(path);
        }
        let _ = remove(prompt);
        return Err("model: cannot start gateway".to_owned());
    };
    if output.code != Some(3) {
        let role_result = match role {
            Some(path) => remove(path),
            None => Ok(()),
        };
        let prompt_result = remove(prompt);
        let failed = |result: &io::Result<()>| matches!(result, Err(e) if e.kind() != io::ErrorKind::NotFound);
        if failed(&prompt_result) {
            return Err("model: cannot remove prompt file".to_owned());
        }
        if failed(&role_result) {
            return Err("model: cannot remove role file".to_owned());
        }
    }
    match output.code {
        Some(0) => {
            String::from_utf8(output.stdout).map_err(|_| "model: invalid UTF-8 answer".to_owned())
        }
        Some(code @ (1 | 2)) => {
            let detail = String::from_utf8_lossy(&output.stderr);
            Err(format!(
                "model: gateway exit {code}: {}",
                detail.trim_end_matches(['\r', '\n'])
            ))
        }
        Some(3) => Err("model: still working; z3 resume last asks again".to_owned()),
        Some(code) => Err(format!("model: unexpected gateway exit: {code}")),
        None => Err("model: gateway ended without an exit code".to_owned()),
    }
}

pub fn gateway_inputs(
    project_key: &str,
    key: &str,
    request: &str,
    home: Option<&Path>,
    mut effect: impl FnMut(&Path, Option<&[u8]>) -> io::Result<()>,
) -> Result<(String, PathBuf, Option<PathBuf>), String> {
    let gateway_key = format!("z3-{project_key}-{}", checksum(key.as_bytes()));
    let planner = key.ends_with(":plan");
    let writer = key.ends_with(":write");
    let search = !planner
        && !writer
        && matches!(
            request.split('\n').nth(3),
            Some("Scope: web" | "Scope: both")
        );
    let Some(home) = home else {
        return Err("model: cannot write prompt file".to_owned());
    };
    let prompt = home.join(format!(".{gateway_key}.prompt"));
    let role = (search || planner || writer).then(|| home.join(format!("{gateway_key}.json")));
    let role_text: &str = if writer {
        WRITER_ROLE
    } else if planner {
        PLAN_ROLE
    } else {
        WEB_ROLE
    };
    if effect(prompt.as_path(), Some(request.as_bytes())).is_err() {
        return Err("model: cannot write prompt file".to_owned());
    }
    if let Some(path) = &role {
        if effect(path.as_path(), Some(role_text.as_bytes())).is_err() {
            let _ = effect(path.as_path(), None);
            let _ = effect(prompt.as_path(), None);
            return Err("model: cannot write role file".to_owned());
        }
    }
    Ok((gateway_key, prompt, role))
}

fn alias_target(alias: &str) -> Option<(&'static str, &str)> {
    Some(match alias {
        "opus" | "sonnet" | "haiku" | "fable" => ("claude", alias),
        "sol" => ("codex", "gpt-6.2-sol"),
        "astra" => ("codex", "gpt-6.3-astra"),
        "terra" => ("codex", "gpt-6.1-terra"),
        "luna" => ("codex", "gpt-6-luna"),
        _ => return None,
    })
}

fn resolve_pair<'a>(alias: &'a str, effort: &'a str) -> Option<[&'a str; 6]> {
    let (provider, model) = alias_target(alias)?;
    if !matches!(effort, "low" | "medium" | "high") {
        return None;
    }
    Some(["--provider", provider, "--model", model, "--effort", effort])
}

fn model_id(s: &str, prefix: &str) -> bool {
    s.len() <= 64
        && s.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn workflow_pair<'a>(model: &'a str, effort: &'a str) -> Option<[&'a str; 6]> {
    let (provider, model) = match alias_target(model) {
        Some(target) => target,
        None if model_id(model, "gpt-") => ("codex", model),
        None if model_id(model, "claude-") => ("claude", model),
        None => return None,
    };
    let known = match effort {
        "low" | "medium" | "high" | "xhigh" | "max" => true,
        "none" | "ultra" => provider == "codex",
        _ => false,
    };
    known.then_some(["--provider", provider, "--model", model, "--effort", effort])
}

fn workflow_flags(
    table: &str,
    preset: &str,
    process: &str,
    role: &str,
) -> Result<Option<String>, usize> {
    if ![preset, process, role].into_iter().all(name) {
        return Ok(None);
    }
    let mut rows = BTreeMap::new();
    for (index, line) in table.lines().enumerate() {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            [] => {}
            [preset, scope, role, model, effort]
                if [preset, scope, role].into_iter().all(name)
                    && (scope == "shared" || !matches!(role, "web" | "project" | "dispatch")) =>
            {
                let flags = workflow_pair(model, effort).ok_or(index + 1)?;
                if rows.insert((preset, scope, role), flags).is_some() {
                    return Err(index + 1);
                }
            }
            _ => return Err(index + 1),
        }
    }
    Ok(rows
        .get(&(preset, process, role))
        .or_else(|| rows.get(&(preset, "shared", role)))
        .map(|flags| flags.join(" ")))
}

fn workflow_result(table: &str, preset: &str, process: &str, role: &str) -> Result<String, String> {
    match workflow_flags(table, preset, process, role) {
        Ok(Some(flags)) => Ok(flags),
        Ok(None) => Err("invalid workflow".to_owned()),
        Err(line) => Err(format!("invalid workflow: line {line}")),
    }
}

fn resolve_preset(level: &str, role: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = level.strip_prefix("p1_")?.split('_').collect();
    if parts.len() != 8 {
        return None;
    }
    let wanted = ["plan", "write", "project", "web"]
        .iter()
        .position(|known| *known == role)?;
    let mut chosen = None;
    for (index, &[alias, effort]) in parts.as_chunks::<2>().0.iter().enumerate() {
        let flags = resolve_pair(alias, effort)?;
        if index == wanted {
            chosen = Some(flags.map(str::to_owned).to_vec());
        }
    }
    chosen
}

fn request_preset(key: &str, request: &str) -> Result<Option<Vec<String>>, &'static str> {
    let direct = if key.ends_with(":plan") {
        Some("plan")
    } else if key.ends_with(":write") {
        Some("write")
    } else {
        None
    };
    let header = request.lines().nth(if direct.is_some() { 2 } else { 5 });
    let Some(level) = header
        .and_then(|line| line.strip_prefix("Level: "))
        .filter(|level| level.starts_with("p1_"))
    else {
        return Ok(None);
    };
    let role = direct.unwrap_or_else(|| {
        let scope = request
            .lines()
            .nth(3)
            .and_then(|line| line.strip_prefix("Scope: "))
            .map(str::trim);
        if matches!(scope, Some("web" | "both")) {
            "web"
        } else {
            "project"
        }
    });
    resolve_preset(level, role)
        .map(Some)
        .ok_or("invalid preset")
}

pub fn gateway_model(
    process: &dyn Process,
    project_key: &str,
    key: &str,
    request: &str,
    home: Option<&Path>,
    cwd: &Path,
    mut effect: impl FnMut(&Path, Option<&[u8]>) -> io::Result<()>,
) -> Result<String, String> {
    let preset = request_preset(key, request)?;
    let (gateway_key, prompt, role) = gateway_inputs(project_key, key, request, home, &mut effect)?;
    let planner = key.ends_with(":plan");
    let writer = key.ends_with(":write");
    let program = process
        .gateway()
        .unwrap_or_else(|| OsString::from("zodchi-gateway"));
    let mut args: Vec<&OsStr> = vec![
        OsStr::new("run"),
        OsStr::new("--context"),
        cwd.as_os_str(),
        OsStr::new("--key"),
        OsStr::new(&gateway_key),
        OsStr::new("--role"),
    ];
    args.push(role.as_deref().map_or(OsStr::new("text"), Path::as_os_str));
    if let Some(flags) = &preset {
        args.extend(flags.iter().map(OsStr::new));
    } else {
        let model = if writer {
            "--model gpt-6.1-terra --effort medium"
        } else if planner {
            "--model gpt-6.2-sol --effort high"
        } else if role.is_some() {
            "--model gpt-6-luna --effort medium"
        } else {
            "--provider claude --model haiku --effort low"
        };
        args.extend(model.split_ascii_whitespace().map(OsStr::new));
    }
    args.push(OsStr::new("--prompt"));
    args.push(prompt.as_os_str());
    let wait = if writer {
        "--answer --wait-sec 460"
    } else if planner {
        "--answer --wait-sec 360"
    } else {
        "--answer --wait-sec 30"
    };
    args.extend(wait.split_ascii_whitespace().map(OsStr::new));
    start_gateway(
        process,
        program.as_os_str(),
        &args,
        prompt.as_path(),
        role.as_deref(),
        |path| effect(path, None),
    )
}

/// Built-in profile table, in the format `select_profile` parses.
pub const DEFAULT_PROFILES: &str = "default openai
openai plan sol high
openai write terra medium
openai project luna high
openai web luna medium
anthropic plan opus high
anthropic write sonnet medium
anthropic project haiku low
anthropic web haiku low
";

/// Resolve `working` or `use_NAME` against a preset table into a frozen level.
pub fn select_profile(table: &str, selector: &str) -> Result<String, String> {
    profile_level(table, selector).ok_or_else(|| "invalid profile".to_owned())
}

fn profile_level(table: &str, selector: &str) -> Option<String> {
    let mut default = None;
    let mut profiles: BTreeMap<&str, BTreeMap<&str, (&str, &str)>> = BTreeMap::new();
    for line in table.lines() {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            [] => {}
            ["default", chosen] if default.is_none() => default = Some(chosen),
            [profile, role, alias, effort]
                if name(profile) && !alias.contains('_') && !effort.contains('_') =>
            {
                let roles = profiles.entry(profile).or_default();
                if roles.insert(role, (alias, effort)).is_some() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    let default = default?;
    let mut levels = BTreeMap::new();
    for (profile, roles) in profiles {
        if roles.len() != 4 {
            return None;
        }
        let mut level = "p1".to_owned();
        for role in ["plan", "write", "project", "web"] {
            let (alias, effort) = roles.get(role)?;
            level.push_str(&format!("_{alias}_{effort}"));
        }
        resolve_preset(&level, "plan")?;
        levels.insert(profile, level);
    }
    if !levels.contains_key(default) {
        return None;
    }
    let wanted = match selector {
        "working" => default,
        _ => selector.strip_prefix("use_")?,
    };
    levels.remove(wanted)
}

struct Measure<'a> {
    name: &'a str,
    limit: u64,
    ceiling: bool,
}

struct Decision<'a> {
    id: &'a str,
    date: &'a str,
    measure: Option<Measure<'a>>,
    wording: &'a str,
}

fn name(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn number(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn measure(s: &str, ceiling_allowed: bool) -> Option<Measure<'_>> {
    let (n, v, ceiling) = if ceiling_allowed {
        if let Some((n, v)) = s.split_once(" <= ") {
            (n, v, true)
        } else {
            let (n, v) = s.split_once(" = ")?;
            (n, v, false)
        }
    } else {
        let (n, v) = s.split_once(" = ")?;
        (n, v, false)
    };
    if !name(n) {
        return None;
    }
    Some(Measure {
        name: n,
        limit: number(v)?,
        ceiling,
    })
}

fn register(text: &str) -> Result<Vec<Decision<'_>>, (usize, &'static str)> {
    let mut decisions: Vec<Decision<'_>> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let fail = |reason| (index + 1, reason);
        let mut fields = line.split(" | ");
        let (Some(id), Some(approver), Some(date), Some(form), Some(wording), None) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(fail("invalid fields"));
        };
        if id != format!("D{}", index + 1) {
            return Err(fail("id out of order"));
        }
        if approver != "owner" {
            return Err(fail("approver is not owner"));
        }
        let date_bytes = date.as_bytes();
        if date_bytes.len() != 10
            || !date_bytes.iter().enumerate().all(|(i, b)| {
                if i == 4 || i == 7 {
                    *b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
        {
            return Err(fail("invalid date"));
        }
        let m = if form == "text" {
            None
        } else {
            Some(measure(form, true).ok_or_else(|| fail("invalid measure"))?)
        };
        if m.as_ref().is_some_and(|m| {
            decisions
                .iter()
                .any(|d| d.measure.as_ref().is_some_and(|old| old.name == m.name))
        }) {
            return Err(fail("duplicate name"));
        }
        if wording.is_empty() {
            return Err(fail("empty wording"));
        }
        decisions.push(Decision {
            id,
            date,
            measure: m,
            wording,
        });
    }
    Ok(decisions)
}

fn claims(text: &str) -> Result<Vec<Measure<'_>>, (usize, &'static str)> {
    let mut result: Vec<Measure<'_>> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let m = measure(line, false).ok_or((index + 1, "invalid claim"))?;
        if result.iter().any(|old| old.name == m.name) {
            return Err((index + 1, "duplicate name"));
        }
        result.push(m);
    }
    Ok(result)
}

fn parse_checks(text: &str) -> Result<BTreeMap<&str, &str>, String> {
    let invalid = || "invalid checks".to_owned();
    let mut checks = BTreeMap::new();
    if text.is_empty() {
        return Err(invalid());
    }
    let mut lines = text.split('\n').peekable();
    while let Some(raw) = lines.next() {
        if raw.is_empty() && lines.peek().is_none() && text.ends_with('\n') {
            break;
        }
        let line = if lines.peek().is_some() {
            raw.strip_suffix('\r').unwrap_or(raw)
        } else {
            raw
        };
        let (id, state) = line.split_once(' ').ok_or_else(invalid)?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !matches!(state, "ok" | "fail" | "skip")
            || checks.insert(id, state).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(checks)
}

fn parse_manifest(text: &str) -> Result<BTreeMap<&str, &str>, String> {
    let invalid = || "invalid manifest".to_owned();
    let mut manifest = BTreeMap::new();
    if text.is_empty() {
        return Err(invalid());
    }
    for line in text.lines() {
        let (id, hash) = line.split_once(' ').ok_or_else(invalid)?;
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || hash.len() != 64
            || !hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || manifest.insert(id, hash).is_some()
        {
            return Err(invalid());
        }
    }
    Ok(manifest)
}

fn parse_required(text: &str) -> Result<std::collections::BTreeSet<&str>, String> {
    let mut required = std::collections::BTreeSet::new();
    for id in text.lines() {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || !required.insert(id)
        {
            return Err("invalid required".to_owned());
        }
    }
    if required.is_empty() {
        return Err("invalid required".to_owned());
    }
    Ok(required)
}

fn summarize_checks(checks: &BTreeMap<&str, &str>) -> (usize, usize, usize) {
    let (mut ok, mut fail, mut skip) = (0, 0, 0);
    for state in checks.values() {
        match *state {
            "ok" => ok += 1,
            "fail" => fail += 1,
            "skip" => skip += 1,
            _ => {}
        }
    }
    (ok, fail, skip)
}

/// Decide whether a trusted set of hard frame breaches warrants a load wait.
pub fn timing_wait(cpu: u8, frames: &[&str]) -> bool {
    cpu >= 80
        && !frames.is_empty()
        && frames
            .iter()
            .all(|frame| matches!(*frame, "hot_check_ms" | "edit_build_ms"))
}

fn capabilities_text(out: &mut dyn Write) {
    let _ = writeln!(out, "zodchi {}", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        out,
        "wrapper: installed zodchi.ps1 (Windows) or zodchi (Unix)"
    );
    for cap in CAPS {
        let args = cap.args.join(" ");
        let _ = writeln!(out, "{}: {args} - {}", cap.via, cap.about);
    }
    let internal = INTERNAL.join(", ");
    let _ = writeln!(
        out,
        "internal (engine/source only, not general project): {internal}"
    );
}

fn json_list(items: &[&str]) -> String {
    let quoted: Vec<String> = items.iter().map(|item| format!("\"{item}\"")).collect();
    format!("[{}]", quoted.join(","))
}

fn capabilities_json(out: &mut dyn Write) {
    let commands: Vec<String> = CAPS
        .iter()
        .map(|cap| {
            format!(
                "{{\"via\":\"{}\",\"args\":{},\"about\":\"{}\"}}",
                cap.via,
                json_list(cap.args),
                cap.about
            )
        })
        .collect();
    let _ = writeln!(
        out,
        "{{\"version\":\"{}\",\"start\":[\"start\",\"working\",\"<goal-file>\"],\"status\":[\"status\"],\"resume\":[\"resume\",\"last\"],\"requires\":[\"trusted-root\",\"clean-git\",\"gateway\"],\"localCommit\":true,\"wrapper\":{{\"windows\":\"zodchi.ps1\",\"unix\":\"zodchi\"}},\"commands\":[{}],\"internal\":{},\"internalKeys\":{}}}",
        env!("CARGO_PKG_VERSION"),
        commands.join(","),
        json_list(INTERNAL),
        json_list(&["start", "status", "resume"])
    );
}

fn dispatch(args: &[String], files: &dyn Files, out: &mut dyn Write) -> Result<u8, String> {
    let (path, claim_path) = match args {
        [cmd, rest @ ..] if cmd == "capabilities" => {
            match rest {
                [] => capabilities_text(out),
                [format] if format == "json" => capabilities_json(out),
                [format] if format == "rebuild" => {
                    let _ = writeln!(out, "cargo {}", PROOF_BUILD.join(" "));
                }
                [format] if format == "planner" => {
                    let _ = writeln!(out, "{PLAN_ROLE}");
                }
                [format] if format == "monitor" => {
                    let _ = out.write_all(b"status - list runs and next actions\nlatest - last run and next action\nsince N - runs after N (0 for all)\n");
                }
                [format] if format == "events" => {
                    let _ = out.write_all(b"{\"cursor\":[\"cursor\"],\"changes\":[\"since\",\"N\"],\"lookup\":[\"run-status\",\"N\"],\"unit\":\"run\",\"readOnly\":true}\n");
                }
                [format] if format == "contract" => {
                    let _ = out.write_all(b"{\"goalFirstLine\":\"Require args: <command>\",\"match\":\"at least one exact args line\",\"before\":\"writer\"}\n");
                }
                [format] if format == "index" => {
                    let _ = out.write_all(b"{\"version\":\"1.0.15\",\"topics\":[\"json\",\"monitor\",\"events\",\"planner\",\"rebuild\"],\"preflight\":[\"preflight\",\"EXPECTED\"],\"trust\":\"explicit\",\"writes\":\"start/resume/retry\"}\n");
                }
                _ => return Err("expected capabilities [json]".to_owned()),
            }
            return Ok(0);
        }
        [cmd, path] if cmd == "asset-lod" => {
            let text = files.read(path)?;
            let invalid = || "invalid lod".to_owned();
            let mut rows = BTreeMap::new();
            for line in text.lines() {
                match line.split_whitespace().collect::<Vec<_>>()[..] {
                    [] => {}
                    [id, lod0, lod1] if name(id) => {
                        let (Some(lod0), Some(lod1)) = (
                            number(lod0).filter(|n| *n > 0),
                            number(lod1).filter(|n| *n > 0),
                        ) else {
                            return Err(invalid());
                        };
                        if rows.insert(id, lod1 < lod0).is_some() {
                            return Err(invalid());
                        }
                    }
                    _ => return Err(invalid()),
                }
            }
            if rows.is_empty() {
                return Err(invalid());
            }
            let mut unsuccessful = false;
            for (id, smaller) in rows {
                unsuccessful |= !smaller;
                let state = if smaller { "ok" } else { "fail" };
                let _ = writeln!(out, "{id} {state}");
            }
            return Ok(u8::from(unsuccessful));
        }
        [cmd, path] if cmd == "asset-duplicates" => {
            let text = files.read(path)?;
            let assets = parse_manifest(&text)?;
            let mut first_by_hash = BTreeMap::new();
            let mut duplicates = false;
            for (id, hash) in assets {
                if let Some(first) = first_by_hash.get(hash) {
                    duplicates = true;
                    let _ = writeln!(out, "{id} {first}");
                } else {
                    first_by_hash.insert(hash, id);
                }
            }
            return Ok(u8::from(duplicates));
        }
        [cmd, list_path, assets_path] if cmd == "asset-required" => {
            let list_text = files.read(list_path)?;
            let assets_text = files.read(assets_path)?;
            let required = parse_required(&list_text)?;
            let assets = parse_manifest(&assets_text)?;
            let mut missing = false;
            for id in required {
                let present = assets.contains_key(id);
                missing |= !present;
                let state = if present { "ok" } else { "skip" };
                let _ = writeln!(out, "{id} {state}");
            }
            return Ok(u8::from(missing));
        }
        [cmd, chosen_path, available_path] if cmd == "asset-match" => {
            let chosen_text = files.read(chosen_path)?;
            let available_text = files.read(available_path)?;
            let chosen = parse_manifest(&chosen_text)?;
            let available = parse_manifest(&available_text)?;
            let mut unsuccessful = false;
            for (id, hash) in chosen {
                let state = match available.get(id) {
                    Some(actual) if *actual == hash => "ok",
                    Some(_) => "fail",
                    None => "skip",
                };
                unsuccessful |= state != "ok";
                let _ = writeln!(out, "{id} {state}");
            }
            return Ok(u8::from(unsuccessful));
        }
        [cmd, old_path, new_path] if cmd == "asset-diff" => {
            let old_text = files.read(old_path)?;
            let new_text = files.read(new_path)?;
            let old = parse_manifest(&old_text)?;
            let new = parse_manifest(&new_text)?;
            let ids: std::collections::BTreeSet<&str> =
                old.keys().chain(new.keys()).copied().collect();
            let mut different = false;
            for id in ids {
                let kind = match (old.get(id), new.get(id)) {
                    (None, Some(_)) => "added",
                    (Some(_), None) => "removed",
                    (Some(a), Some(b)) if a != b => "changed",
                    _ => continue,
                };
                different = true;
                let _ = writeln!(out, "{kind} {id}");
            }
            return Ok(u8::from(different));
        }
        [cmd, first_path, second_path] if cmd == "checks-merge" => {
            let first_text = files.read(first_path)?;
            let second_text = files.read(second_path)?;
            let mut checks = parse_checks(&first_text)?;
            let second = parse_checks(&second_text)?;
            if second.keys().any(|id| checks.contains_key(id)) {
                return Err("duplicate check".to_owned());
            }
            checks.extend(second);
            let mut unsuccessful = false;
            for (id, state) in checks {
                unsuccessful |= state != "ok";
                let _ = writeln!(out, "{id} {state}");
            }
            return Ok(u8::from(unsuccessful));
        }
        [cmd, old_path, new_path] if cmd == "checks-diff" => {
            let old_text = files.read(old_path)?;
            let new_text = files.read(new_path)?;
            let old = parse_checks(&old_text)?;
            let new = parse_checks(&new_text)?;
            let ids: std::collections::BTreeSet<&str> =
                old.keys().chain(new.keys()).copied().collect();
            let mut regression = false;
            for id in ids {
                let before = old.get(id).copied();
                let after = new.get(id).copied();
                if before == after {
                    continue;
                }
                regression |= match (before, after) {
                    (Some(_), None) => true,
                    (Some("ok"), Some(state)) => state != "ok",
                    (None, Some(state)) => state != "ok",
                    _ => false,
                };
                let _ = writeln!(
                    out,
                    "{id} {} {}",
                    before.unwrap_or("missing"),
                    after.unwrap_or("missing")
                );
            }
            return Ok(u8::from(regression));
        }
        [cmd, old_path, new_path] if cmd == "metrics-diff" => {
            let old_text = files.read(old_path)?;
            let new_text = files.read(new_path)?;
            let invalid = || "invalid metrics".to_owned();
            let old = claims(&old_text).map_err(|_| invalid())?;
            let new = claims(&new_text).map_err(|_| invalid())?;
            if old.is_empty() || new.is_empty() {
                return Err(invalid());
            }
            let old: BTreeMap<&str, u64> = old.into_iter().map(|m| (m.name, m.limit)).collect();
            let new: BTreeMap<&str, u64> = new.into_iter().map(|m| (m.name, m.limit)).collect();
            let names: std::collections::BTreeSet<&str> =
                old.keys().chain(new.keys()).copied().collect();
            for name in names {
                let before = old.get(name);
                let after = new.get(name);
                if before == after {
                    continue;
                }
                let before = before.map_or_else(|| "missing".to_owned(), u64::to_string);
                let after = after.map_or_else(|| "missing".to_owned(), u64::to_string);
                let _ = writeln!(out, "{name} {before} {after}");
            }
            return Ok(0);
        }
        [cmd, limits_path, actual_path] if cmd == "budget" => {
            let limits_text = files.read(limits_path)?;
            let actual_text = files.read(actual_path)?;
            let invalid = || "invalid budget".to_owned();
            let limits = claims(&limits_text).map_err(|_| invalid())?;
            let actual = claims(&actual_text).map_err(|_| invalid())?;
            if limits.is_empty() || actual.is_empty() {
                return Err(invalid());
            }
            let mut unsuccessful = false;
            for limit in limits {
                let state = match actual.iter().find(|m| m.name == limit.name) {
                    Some(measured) if measured.limit <= limit.limit => "ok",
                    Some(_) => "fail",
                    None => "skip",
                };
                unsuccessful |= state != "ok";
                let _ = writeln!(out, "{} {state}", limit.name);
            }
            return Ok(u8::from(unsuccessful));
        }
        [cmd, path] if cmd == "checks-issues" => {
            let text = files.read(path)?;
            let checks = parse_checks(&text)?;
            let mut issues = false;
            for (id, state) in checks {
                if matches!(state, "fail" | "skip") {
                    issues = true;
                    let _ = writeln!(out, "{id} {state}");
                }
            }
            return Ok(u8::from(issues));
        }
        [cmd, path] if cmd == "checks" => {
            let text = files.read(path)?;
            let checks = parse_checks(&text)?;
            let (ok, fail, skip) = summarize_checks(&checks);
            let _ = writeln!(out, "ok {ok} fail {fail} skip {skip}");
            return Ok(u8::from(fail != 0 || skip != 0));
        }
        [cmd, path, required_path] if cmd == "checks" => {
            let text = files.read(path)?;
            let checks = parse_checks(&text)?;
            let required_text = files.read(required_path)?;
            let required = parse_required(&required_text)?;
            let missing: Vec<&str> = required
                .into_iter()
                .filter(|id| !checks.contains_key(id))
                .collect();
            let (ok, fail, skip) = summarize_checks(&checks);
            let _ = writeln!(
                out,
                "ok {ok} fail {fail} skip {skip} missing {}",
                missing.len()
            );
            for id in &missing {
                let _ = writeln!(out, "missing {id}");
            }
            return Ok(u8::from(fail != 0 || skip != 0 || !missing.is_empty()));
        }
        [cmd, expected] if cmd == "preflight" => {
            let revision = files.clean_revision()?;
            if revision != *expected {
                return Err("preflight: revision changed".to_owned());
            }
            let _ = writeln!(out, "{revision}");
            return Ok(0);
        }
        [cmd, key1, text1, key2, text2] if cmd == "same-key" => {
            let result = if content_sensitive_key(key1, text1) == content_sensitive_key(key2, text2)
            {
                "same"
            } else {
                "different"
            };
            let _ = writeln!(out, "{result}");
            return Ok(0);
        }
        [cmd, path, selector] if cmd == "profile" => {
            let table = files.read(path).map_err(|_| "invalid profile")?;
            let level = select_profile(&table, selector)?;
            let _ = writeln!(out, "{level}");
            return Ok(0);
        }
        [cmd, selector] if cmd == "defaults" => {
            let level = select_profile(DEFAULT_PROFILES, selector)?;
            let _ = writeln!(out, "{level}");
            return Ok(0);
        }
        [cmd, selector, role] if cmd == "defaults" => {
            let level = select_profile(DEFAULT_PROFILES, selector)?;
            let flags = resolve_preset(&level, role).ok_or("invalid preset")?;
            let _ = writeln!(out, "{}", flags.join(" "));
            return Ok(0);
        }
        [cmd, path, preset, process, role] if cmd == "workflow" => {
            let table = files.read(path)?;
            let flags = workflow_result(&table, preset, process, role)?;
            let _ = writeln!(out, "{flags}");
            return Ok(0);
        }
        [cmd, level, role] if cmd == "preset" => {
            let flags = resolve_preset(level, role).ok_or("invalid preset")?;
            let _ = writeln!(out, "{}", flags.join(" "));
            return Ok(0);
        }
        [cmd, rest @ ..] if cmd == "timing" => {
            let [cpu, frames @ ..] = rest else {
                return Err("timing: expected CPU FRAME [FRAME ...]".to_owned());
            };
            let cpu = number(cpu)
                .filter(|cpu| *cpu <= 100)
                .ok_or("timing: invalid CPU percentage")? as u8;
            if frames.is_empty() {
                return Err("timing: expected at least one frame".to_owned());
            }
            let frames: Vec<&str> = frames.iter().map(String::as_str).collect();
            let decision = if timing_wait(cpu, &frames) {
                "wait"
            } else {
                "replan"
            };
            let _ = writeln!(out, "{decision}");
            return Ok(0);
        }
        [cmd, rest @ ..] if cmd == "start" => {
            if rest.len() < 2 {
                return Err("start: expected <level> <goal-file> [<attached-file> ...]".to_owned());
            }
            let revision = files.clean_revision()?;
            let code = run::research("plan", rest, files, out)?;
            if code != 0 {
                return Ok(code);
            }
            let last = ["last".to_owned()];
            let mut remaining = 4;
            let mut retries = 0;
            let mut replanned = false;
            while remaining > 0 {
                if files.clean_revision()? != revision {
                    return Err("start: HEAD changed".to_owned());
                }
                match run::research("resume", &last, files, out) {
                    Ok(0) => remaining -= 1,
                    Err(reason)
                        if !replanned
                            && retries < 2
                            && (reason.starts_with("gate: refused: ")
                                || reason.starts_with("plan: case proof refused: "))
                            && reason.ends_with("; next: plan-again") =>
                    {
                        if files.clean_revision()? != revision {
                            return Err("start: HEAD changed".to_owned());
                        }
                        let _ = writeln!(out, "{reason}");
                        let code = run::research("replan", rest, files, out)?;
                        if code != 0 {
                            return Ok(code);
                        }
                        replanned = true;
                        if remaining == 1 {
                            retries += 1;
                        }
                        remaining = 4;
                    }
                    Err(reason)
                        if reason.ends_with("; next: write-again")
                            && !reason.contains("model error:")
                            && retries < 2 =>
                    {
                        if files.clean_revision()? != revision {
                            return Err("start: HEAD changed".to_owned());
                        }
                        let _ = writeln!(out, "{reason}");
                        run::research("retry", &last, files, out)?;
                        retries += 1;
                        remaining = 2;
                    }
                    result => return result,
                }
            }
            return Ok(0);
        }
        [cmd, id] if cmd == "since" => {
            let since = number(id).ok_or("expected run number")?;
            let mut rows: Vec<u8> = Vec::new();
            let code = run::research("status", &[], files, &mut rows)?;
            let text =
                std::str::from_utf8(&rows).map_err(|_| "status: invalid UTF-8".to_owned())?;
            for line in text.split_inclusive('\n') {
                let selected = line
                    .strip_prefix("run ")
                    .and_then(|rest| rest.split_once(':'))
                    .and_then(|(id, _)| number(id))
                    .is_some_and(|id| id > since);
                if selected || line.starts_with("journal: incomplete tail, ") {
                    let _ = out.write_all(line.as_bytes());
                }
            }
            return Ok(code);
        }
        [cmd, id] if cmd == "run-status" => {
            let wanted = number(id).ok_or("expected run number")?;
            let mut rows = Vec::new();
            let code = run::research("status", &[], files, &mut rows)?;
            let text =
                std::str::from_utf8(&rows).map_err(|_| "status: invalid UTF-8".to_owned())?;
            if text
                .lines()
                .any(|line| line.starts_with("journal: incomplete tail"))
            {
                return Err("incomplete journal".to_owned());
            }
            let line = text
                .split_inclusive('\n')
                .find(|line| {
                    line.strip_prefix("run ")
                        .and_then(|rest| rest.split_once(':'))
                        .and_then(|(id, _)| number(id))
                        == Some(wanted)
                })
                .ok_or("run not found")?;
            let _ = out.write_all(line.as_bytes());
            return Ok(code);
        }
        [cmd] if cmd == "cursor" => {
            let mut rows = Vec::new();
            let code = run::research("status", &[], files, &mut rows)?;
            let text =
                std::str::from_utf8(&rows).map_err(|_| "status: invalid UTF-8".to_owned())?;
            if text
                .lines()
                .any(|line| line.starts_with("journal: incomplete tail"))
            {
                return Err("incomplete journal".to_owned());
            }
            let id = match text.lines().rev().find(|line| line.starts_with("run ")) {
                Some(line) => {
                    let id = line
                        .strip_prefix("run ")
                        .and_then(|rest| rest.split_once(':'))
                        .map(|(id, _)| id)
                        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                        .ok_or("status: invalid run")?;
                    id
                }
                None if text.lines().any(|line| line == "No runs.") => "0",
                None => return Err("status: invalid run".to_owned()),
            };
            let _ = writeln!(out, "{id}");
            return Ok(code);
        }
        [cmd] if cmd == "handoff" => {
            let mut rows: Vec<u8> = Vec::new();
            let code = dispatch(&["latest".to_owned()], files, &mut rows)?;
            let _ = out.write_all(b"zodchi 1.0.15\ncapabilities index\n");
            let _ = out.write_all(&rows);
            return Ok(code);
        }
        [cmd] if cmd == "latest" => {
            let mut rows = Vec::new();
            let code = run::research("status", &[], files, &mut rows)?;
            let mut lines = rows.split_inclusive(|b| *b == b'\n').rev();
            let last = lines.next().unwrap_or(b"No runs.\n");
            if last.starts_with(b"journal: incomplete tail, ") {
                let _ = out.write_all(lines.next().unwrap_or(b"No runs.\n"));
                let _ = out.write_all(last);
            } else {
                let _ = out.write_all(last);
            }
            return Ok(code);
        }
        [cmd, rest @ ..]
            if matches!(
                cmd.as_str(),
                "research" | "resume" | "status" | "plan" | "retry"
            ) =>
        {
            return run::research(cmd, rest, files, out)
        }
        [a, b, path] if a == "decisions" && b == "show" => (path, None),
        [a, b, path, claims] if a == "decisions" && b == "check" => (path, Some(claims)),
        _ => return Err("unknown argument".to_owned()),
    };
    let text = files.read(path)?;
    let decisions = register(&text).map_err(|(line, reason)| format!("{path}:{line}: {reason}"))?;
    if let Some(claim_path) = claim_path {
        let text = files.read(claim_path)?;
        let claims =
            claims(&text).map_err(|(line, reason)| format!("{claim_path}:{line}: {reason}"))?;
        let mut matched = 0;
        let mut violated = 0;
        for decision in &decisions {
            if let Some(m) = &decision.measure {
                if let Some(c) = claims.iter().find(|c| c.name == m.name) {
                    matched += 1;
                    if (m.ceiling && c.limit > m.limit) || (!m.ceiling && c.limit != m.limit) {
                        violated += 1;
                        let op = if m.ceiling { "<=" } else { "=" };
                        let _ = writeln!(
                            out,
                            "{} {}: decided {} {}, claimed {}",
                            decision.id, m.name, op, m.limit, c.limit
                        );
                    }
                }
            }
        }
        let _ = writeln!(out, "decisions checked: {matched}, violated: {violated}");
        Ok(u8::from(violated != 0))
    } else {
        if decisions.is_empty() {
            let _ = writeln!(out, "No approved decisions.");
        } else {
            let _ = writeln!(
                out,
                "Approved decisions (binding; only the owner changes them):"
            );
            for d in decisions {
                if let Some(m) = d.measure {
                    let op = if m.ceiling { "<=" } else { "=" };
                    let _ = writeln!(
                        out,
                        "{} (owner, {}) {} {} {}: {}",
                        d.id, d.date, m.name, op, m.limit, d.wording
                    );
                } else {
                    let _ = writeln!(out, "{} (owner, {}): {}", d.id, d.date, d.wording);
                }
            }
        }
        Ok(0)
    }
}

pub fn entry(args: &[String], files: &dyn Files, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    std::hint::black_box(option_env!("Z3_EDIT_PROBE"));
    match args {
        args if args.is_empty()
            || matches!(args, [arg] if arg == "version" || arg == "--version") =>
        {
            let _ = out.write_all(b"zodchi 1.0.15\n");
            0
        }
        [arg] if arg == "--help" => {
            let _ = out.write_all(b"usage: zodchi [--help]\n       zodchi capabilities [json]\n       zodchi decisions show <register>\n       zodchi decisions check <register> <claims>\n");
            0
        }
        [cmd, topic] if cmd == "capabilities" && topic == "verify" => {
            let _ = writeln!(out, "{VERIFY}");
            0
        }
        [cmd, topic] if cmd == "capabilities" && topic == "privacy" => {
            let _ = writeln!(out, "{PRIVACY}");
            0
        }
        [cmd, topic] if cmd == "capabilities" && topic == "workflows" => {
            let _ = writeln!(out, "{WORKFLOWS}");
            0
        }
        _ => match dispatch(args, files, out) {
            Ok(code) => code,
            Err(message) => {
                let _ = writeln!(err, "z3: {message}");
                2
            }
        },
    }
}

const GATE_INVALID: &str = "invalid z3-gate.txt";
const GATE_CHECK_INVALID: &str = "invalid check report";
const GATE_MISMATCH: &str = "check verdict does not match exit code";
const RECEIPT_KEYS: [&str; 7] = [
    "verdict",
    "failed_step",
    "reason",
    "hot_check_ms",
    "cases",
    "case_failures",
    "breaches",
];

struct GateCommands<'a> {
    format: Vec<&'a str>,
    check: Vec<&'a str>,
}

type ReceiptFields<'a> = BTreeMap<String, &'a str>;

fn gate_field(field: &str) -> bool {
    !field.is_empty() && field.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn parse_gate_commands(text: &str, stdin: bool) -> Result<GateCommands<'_>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let [format_line, check_line] = lines.as_slice() else {
        return Err(GATE_INVALID.to_owned());
    };
    let format_fields: Vec<&str> = format_line.split('\t').collect();
    let check_fields: Vec<&str> = check_line.split('\t').collect();
    if check_fields.first() != Some(&"check") {
        return Err(GATE_INVALID.to_owned());
    }
    let check_rest = &check_fields[1..];
    if stdin {
        if *format_line != "format-stdin\trustfmt\t--emit\tstdout\t--edition\t2021"
            || check_rest.is_empty()
            || !check_rest.iter().all(|field| gate_field(field))
            || check_rest.contains(&"{changed}")
        {
            return Err(GATE_INVALID.to_owned());
        }
        return Ok(GateCommands {
            format: format_fields[1..].to_vec(),
            check: check_rest.to_vec(),
        });
    }
    if format_fields.first() != Some(&"format") {
        return Err(GATE_INVALID.to_owned());
    }
    let format_rest = &format_fields[1..];
    let Some((changed, format_args)) = format_rest.split_last() else {
        return Err(GATE_INVALID.to_owned());
    };
    if *changed != "{changed}" || format_args.is_empty() || check_rest.is_empty() {
        return Err(GATE_INVALID.to_owned());
    }
    let fields_ok = format_args
        .iter()
        .chain(check_rest.iter())
        .all(|field| gate_field(field));
    let changed_ok = !format_args.contains(&"{changed}") && !check_rest.contains(&"{changed}");
    if !fields_ok || !changed_ok {
        return Err(GATE_INVALID.to_owned());
    }
    Ok(GateCommands {
        format: format_args.to_vec(),
        check: check_rest.to_vec(),
    })
}

pub fn validate_gate_commands(text: &str) -> Result<(), String> {
    parse_gate_commands(text, false).map(|_| ())
}

fn gate_receipt_bytes(stdout: &[u8]) -> &[u8] {
    let body = stdout
        .strip_suffix(b"\r\n")
        .or_else(|| stdout.strip_suffix(b"\n"))
        .unwrap_or(stdout);
    match body.iter().rposition(|b| *b == b'\n') {
        Some(at) => &body[at + 1..],
        None => body,
    }
}

fn skip_layout(rest: &mut &str) {
    *rest = rest.trim_start_matches([' ', '\t']);
}

fn hex4(tail: &mut &str) -> Option<u32> {
    let digits = tail.get(..4)?;
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(digits, 16).ok()?;
    *tail = &tail[4..];
    Some(value)
}

fn json_string(rest: &mut &str) -> Option<String> {
    let mut tail = rest.strip_prefix('"')?;
    let mut out = String::new();
    loop {
        let c = tail.chars().next()?;
        tail = &tail[c.len_utf8()..];
        match c {
            '"' => {
                *rest = tail;
                return Some(out);
            }
            '\\' => {
                let e = tail.chars().next()?;
                tail = &tail[e.len_utf8()..];
                match e {
                    '"' | '\\' | '/' => out.push(e),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let high = hex4(&mut tail)?;
                        let code = if (0xD800..0xDC00).contains(&high) {
                            tail = tail.strip_prefix("\\u")?;
                            let low = hex4(&mut tail)?;
                            if !(0xDC00..0xE000).contains(&low) {
                                return None;
                            }
                            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                        } else if (0xDC00..0xE000).contains(&high) {
                            return None;
                        } else {
                            high
                        };
                        out.push(char::from_u32(code)?);
                    }
                    _ => return None,
                }
            }
            c if (c as u32) < 0x20 => return None,
            c => out.push(c),
        }
    }
}

fn digits(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_digit) {
        at += 1;
    }
    at
}

fn json_number(rest: &mut &str) -> Option<()> {
    let text: &str = rest;
    let bytes = text.as_bytes();
    let mut at = usize::from(bytes.first() == Some(&b'-'));
    match *bytes.get(at)? {
        b'0' => at += 1,
        b'1'..=b'9' => at = digits(bytes, at + 1),
        _ => return None,
    }
    if bytes.get(at) == Some(&b'.') {
        let end = digits(bytes, at + 1);
        if end == at + 1 {
            return None;
        }
        at = end;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let mut start = at + 1;
        if matches!(bytes.get(start), Some(b'+' | b'-')) {
            start += 1;
        }
        let end = digits(bytes, start);
        if end == start {
            return None;
        }
        at = end;
    }
    *rest = &text[at..];
    Some(())
}

fn literal(rest: &mut &str, word: &str) -> Option<()> {
    *rest = rest.strip_prefix(word)?;
    Some(())
}

fn json_array(rest: &mut &str, depth: u8) -> Option<()> {
    if depth >= 16 {
        return None;
    }
    *rest = rest.strip_prefix('[')?;
    skip_layout(rest);
    if let Some(after) = rest.strip_prefix(']') {
        *rest = after;
        return Some(());
    }
    loop {
        skip_layout(rest);
        json_value(rest, depth + 1)?;
        skip_layout(rest);
        if let Some(after) = rest.strip_prefix(',') {
            *rest = after;
            continue;
        }
        *rest = rest.strip_prefix(']')?;
        return Some(());
    }
}

fn json_object(rest: &mut &str, depth: u8) -> Option<()> {
    if depth >= 16 {
        return None;
    }
    *rest = rest.strip_prefix('{')?;
    skip_layout(rest);
    if let Some(after) = rest.strip_prefix('}') {
        *rest = after;
        return Some(());
    }
    loop {
        skip_layout(rest);
        json_string(rest)?;
        skip_layout(rest);
        *rest = rest.strip_prefix(':')?;
        skip_layout(rest);
        json_value(rest, depth + 1)?;
        skip_layout(rest);
        if let Some(after) = rest.strip_prefix(',') {
            *rest = after;
            continue;
        }
        *rest = rest.strip_prefix('}')?;
        return Some(());
    }
}

fn json_value(rest: &mut &str, depth: u8) -> Option<()> {
    let first = *rest.as_bytes().first()?;
    match first {
        b'"' => json_string(rest).map(|_| ()),
        b'{' => json_object(rest, depth),
        b'[' => json_array(rest, depth),
        b't' => literal(rest, "true"),
        b'f' => literal(rest, "false"),
        b'n' => literal(rest, "null"),
        _ => json_number(rest),
    }
}

fn receipt_fields(line: &str) -> Option<ReceiptFields<'_>> {
    let mut rest = line;
    skip_layout(&mut rest);
    rest = rest.strip_prefix('{')?;
    let mut fields = BTreeMap::new();
    skip_layout(&mut rest);
    if let Some(after) = rest.strip_prefix('}') {
        rest = after;
    } else {
        loop {
            skip_layout(&mut rest);
            let key = json_string(&mut rest)?;
            skip_layout(&mut rest);
            rest = rest.strip_prefix(':')?;
            skip_layout(&mut rest);
            let start = rest;
            json_value(&mut rest, 0)?;
            let raw = &start[..start.len() - rest.len()];
            if fields.insert(key, raw).is_some() {
                return None;
            }
            skip_layout(&mut rest);
            if let Some(after) = rest.strip_prefix(',') {
                rest = after;
                continue;
            }
            rest = rest.strip_prefix('}')?;
            break;
        }
    }
    skip_layout(&mut rest);
    rest.is_empty().then_some(fields)
}

fn decoded(raw: &str) -> Option<String> {
    let mut rest = raw;
    let text = json_string(&mut rest)?;
    rest.is_empty().then_some(text)
}

fn receipt_header(line: &str) -> Option<(i32, String)> {
    if line.contains(['\r', '\n']) {
        return None;
    }
    let fields = receipt_fields(line)?;
    if RECEIPT_KEYS.iter().any(|key| !fields.contains_key(*key)) {
        return None;
    }
    if !fields["breaches"].starts_with('[') {
        return None;
    }
    let measures = ["hot_check_ms", "cases", "case_failures"];
    match decoded(fields["verdict"])?.as_str() {
        "green" => {
            if fields["failed_step"] != "null" || fields["reason"] != "null" {
                return None;
            }
            if number(fields["case_failures"]) != Some(0) {
                return None;
            }
            for key in measures {
                number(fields[key])?;
            }
            let inner = fields["breaches"].strip_prefix('[')?.strip_suffix(']')?;
            if !inner.trim_matches([' ', '\t']).is_empty() {
                return None;
            }
            Some((0, "+".to_owned()))
        }
        verdict @ ("refused" | "failed") => {
            let step = decoded(fields["failed_step"])?;
            let reason = decoded(fields["reason"])?;
            if step.trim().is_empty() || reason.trim().is_empty() {
                return None;
            }
            for key in measures {
                if fields[key] != "null" {
                    number(fields[key])?;
                }
            }
            let (code, mark) = if verdict == "refused" {
                (1, '!')
            } else {
                (2, '-')
            };
            Some((
                code,
                format!("{mark}{}: {}", step.escape_debug(), reason.escape_debug()),
            ))
        }
        _ => None,
    }
}

pub fn run_gate_commands(
    process: &dyn Process,
    text: &str,
    changes: &[(&str, &str, &str)],
) -> Result<String, String> {
    let commands = parse_gate_commands(text, false)?;
    let mut format_args: Vec<&OsStr> = commands.format[1..]
        .iter()
        .map(|arg| OsStr::new(*arg))
        .collect();
    format_args.extend(changes.iter().map(|(path, _, _)| OsStr::new(*path)));
    let Ok(formatted) = process.start(OsStr::new(commands.format[0]), &format_args) else {
        return Err("cannot start format command".to_owned());
    };
    let Some(code) = formatted.code else {
        return Err("format command ended without an exit code".to_owned());
    };
    if code != 0 {
        return Ok(format!(
            "-format: exit {code}\n{{\"verdict\":\"failed\",\"failed_step\":\"format\",\"reason\":\"exit {code}\",\"hot_check_ms\":null,\"cases\":null,\"case_failures\":null,\"breaches\":[]}}"
        ));
    }
    let check_args: Vec<&OsStr> = commands.check[1..]
        .iter()
        .map(|arg| OsStr::new(*arg))
        .collect();
    let Ok(checked) = process.start(OsStr::new(commands.check[0]), &check_args) else {
        return Err("cannot start check command".to_owned());
    };
    checked_receipt(&checked)
}

pub fn checked_receipt(checked: &ProcessOutput) -> Result<String, String> {
    let line = std::str::from_utf8(gate_receipt_bytes(&checked.stdout))
        .map_err(|_| GATE_CHECK_INVALID.to_owned())?;
    let (expected, header) = receipt_header(line).ok_or_else(|| GATE_CHECK_INVALID.to_owned())?;
    if checked.code != Some(expected) {
        return Err(GATE_MISMATCH.to_owned());
    }
    Ok(format!("{header}\n{line}"))
}

#[cfg(test)]
mod capabilities_tests {
    use super::*;

    #[test]
    fn json_keeps_old_keys_and_adds_the_registry() {
        let mut out = Vec::new();
        capabilities_json(&mut out);
        let text = String::from_utf8(out).unwrap();
        let fields = receipt_fields(text.trim_end()).unwrap();
        for key in [
            "version",
            "start",
            "status",
            "resume",
            "requires",
            "localCommit",
            "wrapper",
            "commands",
            "internal",
        ] {
            assert!(fields.contains_key(key), "{key}");
        }
        let version = decoded(fields["version"]);
        assert_eq!(version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn text_lists_every_command_and_internal_tool() {
        let mut out = Vec::new();
        capabilities_text(&mut out);
        let text = String::from_utf8(out).unwrap();
        let head = format!("zodchi {}\n", env!("CARGO_PKG_VERSION"));
        assert!(text.starts_with(&head));
        for cap in CAPS {
            let line = format!("{}: {} - {}\n", cap.via, cap.args.join(" "), cap.about);
            assert!(text.contains(&line), "{line}");
        }
        assert!(text.contains(&INTERNAL.join(", ")));
    }

    #[test]
    fn separates_shipped_commands_from_internal_ones() {
        assert_eq!(INTERNAL, ["start working", "status", "resume last"]);
        for (name, via) in [
            ("project check", "wrapper"),
            ("project apply", "wrapper"),
            ("project run", "wrapper"),
            ("project staged", "wrapper"),
            ("marketing", "wrapper"),
            ("asset-match", "native"),
            ("research", "native"),
        ] {
            let words: Vec<&str> = name.split(' ').collect();
            let shipped = CAPS
                .iter()
                .any(|cap| cap.via == via && cap.args.starts_with(&words));
            assert!(shipped, "{name}");
            assert!(!INTERNAL.contains(&name), "{name}");
        }
        assert!(CAPS
            .iter()
            .any(|cap| cap.args == ["asset-match", "CHOSEN", "AVAILABLE"]));
        let transfer = ["SAME_ARGS", "--resume", "UUID", "--commit"];
        assert!(CAPS.iter().any(|cap| cap.args == transfer));
        for cap in CAPS {
            assert_ne!(cap.about, cap.args.join(" "));
            if cap.args.contains(&"--commit") {
                assert!(cap.args.windows(2).any(|pair| pair == ["--resume", "UUID"]));
            }
        }
    }

    #[test]
    fn json_marks_legacy_keys_as_internal() {
        let mut out = Vec::new();
        capabilities_json(&mut out);
        let text = String::from_utf8(out).unwrap();
        let fields = receipt_fields(text.trim_end()).unwrap();
        assert_eq!(fields["internalKeys"], r#"["start","status","resume"]"#);
        for key in ["start", "status", "resume"] {
            assert!(fields[key].starts_with('['), "{key}");
        }
    }

    #[test]
    fn registry_needs_no_json_escaping() {
        let words = CAPS
            .iter()
            .flat_map(|cap| cap.args.iter().chain([&cap.about, &cap.via]));
        for word in words.chain(INTERNAL) {
            assert!(!word.contains(['"', '\\']), "{word}");
        }
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::*;

    fn resolve(table: &str) -> Result<String, String> {
        workflow_result(table, "default", "build", "plan")
    }

    fn row(model: &str, effort: &str) -> String {
        format!("default build plan {model} {effort}\n")
    }

    fn flags(provider: &str, model: &str, effort: &str) -> Result<String, String> {
        let text = format!("--provider {provider} --model {model} --effort {effort}");
        Ok(text)
    }

    #[test]
    fn resolves_full_ids_and_aliases() {
        for (model, effort, provider, target) in [
            ("gpt-7.1-codex", "max", "codex", "gpt-7.1-codex"),
            ("gpt-7.1-codex", "none", "codex", "gpt-7.1-codex"),
            ("gpt-7.1-codex", "ultra", "codex", "gpt-7.1-codex"),
            ("claude-opus-5-5", "xhigh", "claude", "claude-opus-5-5"),
            ("claude-sonnet-5-5", "max", "claude", "claude-sonnet-5-5"),
            ("sol", "high", "codex", "gpt-6.2-sol"),
            ("opus", "max", "claude", "opus"),
        ] {
            let expected = flags(provider, target, effort);
            assert_eq!(resolve(&row(model, effort)), expected);
        }
        let longest = format!("gpt-{}", "a".repeat(60));
        let expected = flags("codex", &longest, "low");
        assert_eq!(resolve(&row(&longest, "low")), expected);
    }

    #[test]
    fn prefers_the_process_row_over_shared() {
        let shared = "default shared plan sol low\n";
        assert_eq!(resolve(shared), flags("codex", "gpt-6.2-sol", "low"));
        let both = format!("{shared}{}", row("opus", "high"));
        assert_eq!(resolve(&both), flags("claude", "opus", "high"));
    }

    #[test]
    fn keeps_the_error_for_missing_preset_or_role() {
        let table = row("sol", "high");
        let missing = Err("invalid workflow".to_owned());
        for (preset, role) in [("other", "plan"), ("default", "write")] {
            let result = workflow_result(&table, preset, "build", role);
            assert_eq!(result, missing);
        }
    }

    #[test]
    fn reports_only_the_line_of_an_invalid_row() {
        let long = format!("gpt-{}", "a".repeat(61));
        for (model, effort) in [
            ("sol", "persistent"),
            ("claude-opus-5-5", "none"),
            ("claude-opus-5-5", "ultra"),
            (long.as_str(), "low"),
            ("gpt-a/b", "low"),
            ("gpt-\u{e9}", "low"),
            ("gpt-", "low"),
            ("claude-", "low"),
            ("gemini-x", "low"),
            ("sol extra", "low"),
        ] {
            let table = format!("\n{}", row(model, effort));
            let expected = Err("invalid workflow: line 2".to_owned());
            assert_eq!(resolve(&table), expected);
        }
        let web = "default build web sol low\n";
        assert_eq!(resolve(web), Err("invalid workflow: line 1".to_owned()));
        let twice = row("sol", "high").repeat(2);
        assert_eq!(resolve(&twice), Err("invalid workflow: line 2".to_owned()));
    }

    #[test]
    fn keeps_legacy_presets_frozen() {
        let level = select_profile(DEFAULT_PROFILES, "working").unwrap();
        let frozen = resolve_preset(&level, "plan").map(|flags| flags.join(" "));
        let expected = "--provider codex --model gpt-6.2-sol --effort high";
        assert_eq!(frozen.as_deref(), Some(expected));
        for plan in ["sol_max", "gpt-7.1-codex_high"] {
            let level = format!("p1_{plan}_sol_high_sol_high_sol_high");
            assert_eq!(resolve_preset(&level, "plan"), None);
        }
    }
}
