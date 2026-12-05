//! Rust workflows for the shared Zodchi CLI. The engine runs workflow steps, preserves their journals and keeps
//! code-package claims compatible with the legacy Claude Code workflow. See docs/flow.md.

#![allow(clippy::result_large_err)]

mod child_package;
#[allow(
    dead_code,
    reason = "red-stage integration of the frozen private queue adapter"
)]
mod codex_delivery;
mod codex_origin;
#[cfg(test)]
mod codex_origin_frozen;
mod command_help;
mod control;
mod guide;
mod input;
mod local_offset;
mod registry;
mod release_sequence;
mod runs;

pub use zodchi_flow_engine::git;
use zodchi_flow_engine::{boundary, budget, catalog, cleanup, input_common, video_media};

// Keep the facade's public imports separate from the engine API used by workflows.
pub mod args {
    pub use zodchi_flow_engine::args::{is_project_configuration, is_protected, parse, rel, Args};
}

pub mod checks {
    pub use zodchi_flow_engine::checks::{
        end_group, find_bash, name, passed, preflight, preflight_tools, remove, result,
        review_output, run_list, sanitize, tail, temp_dir, Phase,
    };
    pub(crate) use zodchi_flow_engine::checks::{reap_unended, DEFAULT_BROWSER_VARIABLE, KEEP};
}

pub mod claims {
    pub use zodchi_flow_engine::claims::{
        caseless, claims_dir, close, extend, file, fold, holds, norm, open,
    };
}

pub mod executor {
    pub use zodchi_flow_engine::executor::{flow_server, for_pick, server, Executor};

    pub mod claude {
        pub use zodchi_flow_engine::executor::claude::{
            call, find_program, message, signed_in, version, Claude, Program, Sent,
        };
    }

    pub mod local {
        pub use zodchi_flow_engine::executor::local::LocalGateway;
    }
}

pub mod gateway {
    pub use zodchi_flow_engine::gateway::{ask, base_key, slug, summary, Call, CallError};
}

pub mod journal {
    pub use zodchi_flow_engine::journal::owner_delivery;
    pub(crate) use zodchi_flow_engine::journal::{
        finished_event, last_state_event, last_write, live_pid, safety_block, status,
        status_outcome, unknown_model_step, StatusHooks, SHUTDOWN_REQUEST,
    };
    pub use zodchi_flow_engine::journal::{flows_dir, is_run_id, new_run_id, Journal, RunLock};
}

pub mod models {
    pub use zodchi_flow_engine::models::{
        claude_enabled, codex_usable, resolve, table, ClaudeGate, Pick, CLAUDE_ENTRY,
        REVIEWER_ROLE, WRITER_ROLE,
    };
}

pub mod patch {
    pub use zodchi_flow_engine::patch::{
        apply, apply_recoverable, claimed_as, no_links, outside, parse, plan, reconcile, Change,
        Edit, Patch, Plan, Refusal,
    };
}

pub mod verify {
    pub use zodchi_flow_engine::verify::{Plan, CONFIG, LEGACY_SKILL, PROJECT_SKILL};
}

pub use control::{sign_in_required, SignIn};

pub mod code_package {
    pub(crate) use crate::registry::code_package_entry::start_child;
    pub use crate::registry::code_package_entry::{start, start_detached};
    pub use zodchi_flow_code_package::{
        resume, Exit, CUT_EXIT, REVIEWER_GATEWAY_ROLE, VERSION, WORKFLOW, WRITER_GATEWAY_ROLE,
    };
}

pub use code_package::{Exit, CUT_EXIT};

use registry::{compiled_catalog, require_workflow};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, IsTerminal},
};
use zodchi_core::config::AGENT_ENV;
use zodchi_core::util::{fail, GatewayError, Result};

pub fn environment_keys() -> impl Iterator<Item = &'static str> {
    [
        AGENT_ENV,
        "ZODCHI_BASH",
        "ZODCHI_CHECK_SLOT_DIR",
        "ZODCHI_DENYLIST",
        "ZODCHI_FLOW_CUT",
        "ZODCHI_TEST_CHECK_SLOT_TMP",
        checks::DEFAULT_BROWSER_VARIABLE,
    ]
    .into_iter()
    .chain(checks::KEEP)
}

pub const USAGE: &str = "Usage: zodchi flow <workflow> --args <file.json> [--detach] [--level <name>]
       zodchi flow code-package --args <file.json> --detach [--notify-origin]
       zodchi flow code-package --resume <run-id> --detach [--notify-origin]
       zodchi flow code-package --args <file.json> --dry-run
       zodchi flow branch-review --args <file.json> --dry-run
       zodchi flow repo-audit --args <file.json> --dry-run
       zodchi flow release-sequence --args <file.json> --dry-run
       zodchi flow verify <commit-or-ref> [--repo <dir>] [--args <file.json>] [--only checks|verify] [--detach]
       zodchi flow verify <commit-or-ref> --release [--repo <dir>] [--detach]
       zodchi flow <workflow> --resume <run-id> [--args <file.json>] [--resume-approval <file.json>] [--rerun <step>] [--detach]
       zodchi flow status <run-id>
       zodchi flow status <run-id> --handoff
       zodchi flow runs [--active]
       zodchi flow attention [--json]
       zodchi flow wait <run-id>... | --all [--timeout-min N]
       zodchi flow cancel <run-id> --reason <text>
       zodchi flow close <run-id> --reason <text>
       zodchi flow apply <run-id>
       zodchi flow integrate <run-id> --onto <ref> [--from <commit>] [--check <command> ...]
       zodchi flow integrate --status <ref>
       zodchi flow integrate --enqueue <run-id> --onto refs/heads/<branch>
       zodchi flow integrate --queue-status refs/heads/<branch>
       zodchi flow integrate --drain refs/heads/<branch>
       zodchi flow integrate --skip <run-id> --onto refs/heads/<branch> --reason <text>
       zodchi flow integrate --replace <run-id> --with <approved-run-id> --onto refs/heads/<branch> --reason <text>
       zodchi flow integrate --withdraw <run-id> --onto refs/heads/<branch> --reason <text>
       zodchi flow land <ref> [--expect <commit>]
       zodchi flow land <queue-ref> --onto refs/heads/<branch> --tip <commit>
       zodchi flow wave validate <plan>
       zodchi flow wave run <plan> [--detach]
       zodchi flow wave resume <wave-id> [--detach]
       zodchi flow wave status <wave-id> [--json]
       zodchi flow wave wait <wave-id> [--timeout-min N]
       zodchi flow wave retry <wave-id> <node> --reason <text>
       zodchi flow wave retry <wave-id> --final
       zodchi flow wave amend <wave-id> --args <file.json>
       zodchi flow wave amend <wave-id> --args <file.json> --expert
       zodchi flow wave accept <wave-id> --reason <text>
       zodchi flow wave skip <wave-id> <node> --reason <text>
       zodchi flow wave land <wave-id>
       zodchi flow cleanup [--apply] [--journals] [--retention-days <n>] [--claims]
       zodchi flow budget <run-id> [--add-calls <n>] [--add-minutes <n>]
       zodchi flow remark <run-id> --file <text>
       zodchi flow reply <run-id> --file <text> [--answered 1,2|all] [--no-new-decisions]
       zodchi flow reply <run-id> --allow-files <file.json> [--file <text>]
       zodchi flow reply <run-id> --file <text> [--context <path> ...]
       zodchi flow video research --args <file.json>
       zodchi flow video publish <run-id> --file <file.json>
       zodchi flow video stats <run-id> --file <file.json>
       zodchi flow voiceover voices
       zodchi flow voiceover plan --args <file.json>
       zodchi flow youtube-publish connect --args <file.json>
       zodchi flow youtube-publish whoami --profile <name>
       zodchi flow list [--repo <directory>]
For a code-package evidence gap reply, use one <gap id>: <option> line per gap. Put supporting text below that line.
For a code-package review-gap reply, --context requires an 'attach context or verification' decision in the answer file.
Prints the result JSON. The journal is ~/.zodchi/flows/<run-id>/.
Exit codes: 0 success, approved or closed by the owner, 1 a wrong call or command failure, 2 refused, stopped or not approved.
In agent mode, exit 3 means sign-in required. For flow wait, exit 3 also covers a timeout (status: timeout).";

const RUN_FLAGS: &[(&str, &str)] = &[
    ("--args", "json-file"),
    ("--resume", "run-id"),
    ("--resume-approval", "json-file"),
    ("--rerun", "step"),
    ("--detach", "boolean"),
    ("--notify-origin", "boolean"),
    ("--dry-run", "boolean"),
    ("--level", "name"),
];

const HELP_FLAGS: [&str; 2] = ["--help", "-h"];
fn unsupported_preview() -> String {
    format!(
        "This command does not support --dry-run. Available workflows: {}.",
        registry::preview_workflows()
    )
}

#[derive(Default)]
struct UsageCommand<'a> {
    flags: BTreeMap<&'a str, &'a str>,
    subcommands: BTreeMap<&'a str, Self>,
}

impl UsageCommand<'_> {
    fn describe(self, name: &str) -> Value {
        let flags: Vec<_> = self
            .flags
            .into_iter()
            .map(|(name, kind)| json!({ "name": name, "valueKind": kind }))
            .collect();
        let subcommands: Vec<_> = self
            .subcommands
            .into_iter()
            .map(|(name, command)| command.describe(name))
            .collect();
        json!({ "name": name, "flags": flags, "subcommands": subcommands })
    }
}

fn documented_commands(usage: &str) -> BTreeMap<&str, UsageCommand<'_>> {
    let mut commands = BTreeMap::new();
    for form in usage.lines().filter_map(command_help::command_form) {
        let mut words = form.split_whitespace().peekable();
        let is_command = |word: &str| word.starts_with(|c: char| c.is_ascii_lowercase());
        let Some(name) = words.next().filter(|word| is_command(word)) else {
            continue;
        };
        let mut command: &mut UsageCommand<'_> = commands.entry(name).or_default();
        while let Some(&word) = words.peek().filter(|word| is_command(word)) {
            words.next();
            command = command.subcommands.entry(word).or_default();
        }
        while let Some(word) = words.next() {
            let word = word.trim_matches(['[', ']']);
            if !word.starts_with("--") {
                continue;
            }
            let value = words.peek().map(|word| word.trim_end_matches(']'));
            let kind = match value {
                Some("<n>") => "integer",
                Some("N") => "number",
                Some("<file.json>") => "json-file",
                Some("<directory>" | "<dir>") => "directory",
                Some("<path>") if word == "--context" => "repo-path",
                Some("<branch-ref>") => "branch-ref",
                Some("<full-oid>") => "full-oid",
                Some("checks|verify") => "checks|verify",
                Some("<text>") if word == "--file" => "text-file",
                Some(kind @ ("<text>" | "<name>")) => kind.trim_matches(['<', '>']),
                Some("1,2|all") => "decision-list",
                Some("stage") if word == "--on" => "stage",
                Some("<cursor|start>") => "cursor|start",
                _ => "boolean",
            };
            command.flags.insert(word, kind);
            if kind != "boolean" {
                words.next();
            }
        }
    }
    commands
}

/// Command and workflow options from this installation's catalog and parser.
pub fn usage() -> Value {
    let mut commands = documented_commands(USAGE);
    commands.extend(documented_commands(command_help::DETAILED_USAGE));
    commands.extend(documented_commands(guide::USAGE));
    let help_flags = HELP_FLAGS.map(|name| (name, "boolean"));
    for (name, command) in &mut commands {
        if command_help::is_control(name) {
            command.flags.extend(help_flags);
        }
        if *name == "wave" {
            for subcommand in command.subcommands.values_mut() {
                subcommand.flags.extend(help_flags);
            }
        }
    }
    for entry in registry::catalog_entries() {
        let name = entry["name"].as_str().expect("workflow name");
        let command = commands.entry(name).or_default();
        let supports_preview = registry::get(name).is_some_and(|entry| entry.dry_run.is_some());
        command
            .flags
            .extend(RUN_FLAGS.iter().copied().filter(|(flag, _)| {
                (*flag != "--dry-run" || supports_preview)
                    && (*flag != "--notify-origin" || name == "code-package")
            }));
        command.flags.extend(help_flags);
    }
    let mut subcommands: Vec<_> = commands
        .into_iter()
        .map(|(name, command)| command.describe(name))
        .collect();
    subcommands
        .push(json!({ "name": "_worker", "flags": [], "subcommands": [], "internal": true }));
    let flags: Vec<_> = HELP_FLAGS
        .iter()
        .map(|name| json!({ "name": name, "valueKind": "boolean" }))
        .collect();
    json!({ "name": "flow", "flags": flags, "subcommands": subcommands })
}

#[derive(Default)]
struct RunOptions<'a> {
    file: Option<&'a str>,
    resume: Option<&'a str>,
    resume_approval: Option<&'a str>,
    rerun: Option<&'a str>,
    detach: bool,
    dry_run: bool,
    notify_origin: bool,
}

fn run_options(tail: &[String]) -> Result<RunOptions<'_>> {
    let mut parsed = RunOptions::default();
    let mut options = tail.iter().map(String::as_str);
    while let Some(flag) = options.next() {
        let value_kind = RUN_FLAGS
            .iter()
            .find(|(name, _)| *name == flag)
            .map(|(_, kind)| *kind);
        match (value_kind, flag) {
            (Some("boolean"), "--detach") if !parsed.detach => parsed.detach = true,
            (Some("boolean"), "--notify-origin") if !parsed.notify_origin => {
                parsed.notify_origin = true
            }
            (Some("boolean"), "--dry-run") if !parsed.dry_run => parsed.dry_run = true,
            (Some("json-file"), "--resume-approval") if parsed.resume_approval.is_none() => {
                parsed.resume_approval = Some(options.next().ok_or_else(|| unexpected(flag))?)
            }
            (Some("json-file"), "--args") if parsed.file.is_none() => {
                parsed.file = Some(options.next().ok_or_else(|| unexpected(flag))?)
            }
            (Some("run-id"), _) => {
                parsed.resume = Some(options.next().ok_or_else(|| unexpected(flag))?)
            }
            (Some("step"), _) => {
                parsed.rerun = Some(options.next().ok_or_else(|| unexpected(flag))?)
            }
            _ => return Err(unexpected(flag)),
        }
    }
    if parsed.notify_origin && !parsed.detach {
        return fail("--notify-origin requires --detach.");
    }
    if parsed.dry_run && (parsed.resume.is_some() || parsed.detach) {
        return fail("--dry-run cannot be used with --resume or --detach.");
    }
    if parsed.resume_approval.is_some() && parsed.resume.is_none() {
        return fail("--resume-approval goes with --resume <run-id>.");
    }
    if parsed.resume_approval.is_some() && parsed.rerun.is_some() {
        return fail("--resume-approval cannot be combined with --rerun.");
    }
    Ok(parsed)
}

fn unexpected(flag: &str) -> GatewayError {
    GatewayError(format!("Unexpected argument: {flag}\n{USAGE}"))
}

fn read_args(file: &str) -> Result<Value> {
    let text = fs::read_to_string(file)
        .map_err(|_| GatewayError(format!("Cannot read the args {file}")))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| GatewayError(format!("The args {file} are not JSON: {error}")))
}

/// Recognize a start before selecting the release that will resolve the workflow name.
pub fn starts_run(args: &[String]) -> bool {
    let Some((name, tail)) = args.split_first() else {
        return false;
    };
    if !level_eligible(name, tail) {
        return false;
    }
    let Ok((tail, _)) = take_project_level(tail) else {
        return false;
    };
    if name == "wave" {
        return matches!(tail.as_slice(), [run, _] if run == "run")
            || matches!(tail.as_slice(), [run, _, detach] if run == "run" && detach == "--detach");
    }
    if name == zodchi_flow_engine::verify::NAME {
        return registry::verify_entry::starts_run(&tail);
    }
    if video_research_start(name, &tail) {
        return true;
    }
    // The launcher may predate workflows in the next release.
    if !name.starts_with(|c: char| c.is_ascii_lowercase())
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || command_help::is_control(name)
    {
        return false;
    }
    run_options(&tail).is_ok_and(|options| {
        // A detached resume starts a worker too, so the caller binds it to its host like a new run.
        let detached_resume = options.file.is_none()
            && options.detach
            && options
                .resume
                .is_some_and(|id| !id.is_empty() && !id.starts_with("--"));
        let new_run = options
            .file
            .is_some_and(|file| !file.is_empty() && !file.starts_with("--"))
            && options.resume.is_none();
        (detached_resume || new_run)
            && options.rerun.is_none()
            && !options.dry_run
            && (!options.notify_origin || name == "code-package")
    })
}

fn video_research_start(name: &str, tail: &[String]) -> bool {
    matches!(tail, [command, flag, _] if name == "video" && command == "research" && flag == "--args")
}

fn level_eligible(name: &str, tail: &[String]) -> bool {
    let mut words = tail.iter();
    let first = loop {
        match words.next() {
            Some(word) if word == "--level" => {
                let value = words.next();
                if name == "wave"
                    && value
                        .and_then(|name| zodchi_flow_engine::journal::ProjectLevel::from_name(name))
                        .is_none()
                {
                    // Let take_project_level report the malformed option before wave dispatch.
                    return true;
                }
            }
            word => break word.map(String::as_str),
        }
    };
    if name == "wave" {
        return matches!(first, Some("run" | "resume"));
    }
    if command_help::is_control(name) {
        return false;
    }
    !matches!(
        (name, first),
        ("video", Some("publish" | "stats"))
            | ("voiceover", Some("voices" | "plan"))
            | ("youtube-publish", Some("connect" | "whoami"))
    )
}

/// Whether a Flow invocation requests help for the catalog, a command, or a wave subcommand.
pub fn requests_help(args: &[String]) -> bool {
    command_help::path(args).is_some()
}

/// Whether the arguments after `flow` include the preview switch. The launcher checks this before any updates.
pub fn requests_dry_run(args: &[String]) -> bool {
    let mut options = args.iter().skip(1);
    while let Some(arg) = options.next() {
        match arg.as_str() {
            "--dry-run" => return true,
            "--args" | "--resume" | "--resume-approval" | "--rerun" | "--file"
            | "--allow-files" | "--profile" | "--repo" | "--reason" | "--only" | "--level" => {
                options.next();
            }
            _ => {}
        }
    }
    false
}

/// Whether a flow call opens the interactive YouTube consent prompt.
pub fn requests_consent(args: &[String]) -> bool {
    let Some((name, tail)) = args.split_first() else {
        return false;
    };
    registry::get(name)
        .and_then(|entry| entry.requests_consent)
        .is_some_and(|requests_consent| requests_consent(tail))
}

/// Open the attached terminal even when the standard streams are redirected.
pub fn controlling_terminal() -> io::Result<fs::File> {
    let name = if cfg!(windows) { "CONOUT$" } else { "/dev/tty" };
    let terminal = fs::OpenOptions::new().read(true).write(true).open(name)?;
    if !terminal.is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "No controlling terminal.",
        ));
    }
    Ok(terminal)
}

/// `zodchi flow wave ...`: the plan check and the reconciler of dependent packages (docs/wave-design.md).
fn wave(args: &[String]) -> Result<Exit> {
    use zodchi_flow_code_package::wave;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["validate", plan] => zodchi_flow_code_package::validate_wave(plan),
        ["run", plan] | ["run", plan, "--detach"] => wave::start(
            plan,
            words.len() == 3,
            control::launch_wave,
            control::WAVE_HOOKS,
        ),
        ["resume", id] => {
            with_resumed_project_level(id, || wave::reconcile_locked(id, control::WAVE_HOOKS))
        }
        ["resume", id, "--detach"] => with_resumed_project_level(id, || control::resume_wave(id)),
        ["status", id] | ["status", id, "--json"] => wave::status(id),
        ["wait", id] => wave::wait(id, None),
        ["wait", id, "--timeout-min", minutes] => {
            let minutes = minutes
                .parse::<f64>()
                .ok()
                .filter(|m| m.is_finite() && *m >= 0.0)
                .ok_or_else(|| {
                    GatewayError(format!(
                        "--timeout-min needs a finite, nonnegative duration in minutes.
{USAGE}"
                    ))
                })?;
            wave::wait(id, Some(minutes))
        }
        ["retry", id, node, "--reason", reason] => wave::retry(id, node, reason),
        ["retry", id, "--final"] => wave::retry_final(id),
        ["amend", id, "--args", path] => wave::amend(id, path),
        ["amend", id, "--args", path, "--expert"] => wave::amend_expert(id, path),
        ["accept", id, "--reason", reason] => wave::accept(id, reason),
        ["skip", id, node, "--reason", reason] => wave::skip(id, node, reason),
        ["land", id] => wave::land(id),
        _ => fail(USAGE),
    }
}

/// Return a structured result, including for commands that default to text in the terminal.
pub fn cli(args: &[String]) -> Result<Exit> {
    dispatch(args, None, false)
}

/// Dispatch for the terminal, which can print a requested text form in place of JSON.
pub fn terminal_cli(args: &[String]) -> Result<(Exit, Option<String>)> {
    let mut text = None;
    let exit = dispatch(args, Some(&mut text), io::stdout().is_terminal())?;
    Ok((exit, text))
}

fn dispatch(args: &[String], text: Option<&mut Option<String>>, interactive: bool) -> Result<Exit> {
    let Some(name) = args.first() else {
        return fail(USAGE);
    };
    if name == "guide" {
        return guide::cli(&args[1..], text);
    }
    if let Some(path) = command_help::path(args) {
        return match path {
            [] => Ok(Exit {
                code: 0,
                result: json!({ "usage": USAGE, "catalog": compiled_catalog() }),
            }),
            [name] if name == "cleanup" => cleanup::cli(&args[1..]),
            [name] if name == "reply" => {
                let mut exit =
                    command_help::usage_for(path).ok_or_else(|| GatewayError(USAGE.into()))?;
                if let Some(usage) = exit.result["usage"].as_str() {
                    exit.result["usage"] = json!(format!(
                        "{usage}\nFor a code-package review-gap reply, --context requires an 'attach context or verification' decision in the answer file."
                    ));
                }
                Ok(exit)
            }
            [name] if !command_help::is_control(name) => {
                let entry = registry::catalog_entry(name)
                    .ok_or_else(|| GatewayError(format!("No workflow {name:?} in zodchi flow. Run zodchi flow list for the catalog.")))?;
                Ok(Exit {
                    code: 0,
                    result: entry.clone(),
                })
            }
            _ => command_help::usage_for(path).ok_or_else(|| GatewayError(USAGE.into())),
        };
    }
    let eligible = level_eligible(name, &args[1..]);
    let (tail, explicit) = if eligible {
        take_project_level(&args[1..])?
    } else {
        (args[1..].to_vec(), None)
    };
    let mut cleaned = vec![name.clone()];
    cleaned.extend(tail);
    let args = cleaned.as_slice();
    let name = &args[0];
    if name == "status"
        && args.iter().any(|arg| arg == "--operator")
        && args
            .iter()
            .any(|arg| matches!(arg.as_str(), "--json" | "--short" | "--handoff"))
    {
        return fail(
            "--operator is a text view; do not combine it with --json, --short, or --handoff.",
        );
    }
    if explicit.is_some()
        && (run_options(&args[1..])
            .is_ok_and(|options| options.resume.is_some() || options.rerun.is_some())
            || (name == "wave" && args.get(1).is_none_or(|arg| arg != "run")))
    {
        return fail("--level is only for a new run.");
    }
    if name == "land-package" {
        return zodchi_flow_code_package::land_package(&args[1..]);
    }
    let entry = registry::get(name);
    let preview = entry.and_then(|entry| entry.dry_run);
    if preview.is_none() && requests_dry_run(args) {
        return fail(unsupported_preview());
    }
    match name.as_str() {
        "cleanup" => return cleanup::cli(&args[1..]),
        "runs" => return runs::list_output(&args[1..], text),
        "attention" => return runs::attention_output(&args[1..], text),
        "wait" => return runs::wait(&args[1..], text),
        "cancel" | "close" => {
            let [_, id, flag, reason] = args else {
                return fail(USAGE);
            };
            if flag != "--reason" {
                return fail(USAGE);
            }
            return control::stop_run(id, reason, name == "cancel");
        }
        _ => {}
    }
    match args {
        [command] if command == "list" => {
            return Ok(Exit {
                code: 0,
                result: compiled_catalog(),
            })
        }
        [command, flag, root] if command == "list" && flag == "--repo" => {
            return Ok(Exit {
                code: 0,
                result: catalog::project(std::path::Path::new(root), compiled_catalog)?,
            });
        }
        [command, id] if command == "status" => {
            let exit = control::status(id)?;
            if let Some(text) = text.filter(|_| interactive) {
                let mut rendered = serde_json::to_string_pretty(&exit.result)
                    .map_err(|error| GatewayError(error.to_string()))?;
                if let Some(line) = runs::accounting_line(&exit.result) {
                    rendered.push('\n');
                    rendered.push_str(&line);
                }
                *text = Some(rendered);
            }
            return Ok(exit);
        }
        [command, id, flag] if command == "status" && flag == "--json" => {
            return control::status(id)
        }
        [command, id, flag] if command == "status" && flag == "--operator" => {
            let (exit, rendered) = runs::operator_status(id)?;
            if let Some(text) = text {
                *text = Some(rendered);
            }
            return Ok(exit);
        }
        [command, id, flag] if command == "status" && flag == "--handoff" => {
            return control::handoff(id)
        }
        [command, id, flag] if command == "status" && flag == "--short" => {
            let exit = runs::short_status(id, false)?;
            if let Some(text) = text {
                *text = Some(control::render_run(&exit.result["run"]));
            }
            return Ok(exit);
        }
        [command, id, flag, json]
            if command == "status" && flag == "--short" && json == "--json" =>
        {
            return runs::short_status(id, false);
        }
        [command, id, flag, mode]
            if command == "status" && flag == "--handoff" && mode == "--text" =>
        {
            let exit = runs::short_status(id, true)?;
            if let Some(text) = text {
                *text = Some(control::render_handoff(&exit.result));
            }
            return Ok(exit);
        }
        [command, id] if command == "apply" => return zodchi_flow_code_package::apply(id),
        [command, rest @ ..] if command == "wave" => {
            if rest.first().is_some_and(|word| word == "run") {
                let level = match resolve_project_level(explicit, std::path::Path::new(".")) {
                    Ok(level) => level,
                    Err(exit) => return Ok(exit),
                };
                return zodchi_flow_engine::journal::with_project_level(level, || wave(rest));
            }
            return wave(rest);
        }
        [command, rest @ ..] if command == "integrate" => {
            return zodchi_flow_code_package::integrate(rest)
        }
        [command, rest @ ..] if command == "land" => return zodchi_flow_code_package::land(rest),
        [command, id, rest @ ..] if command == "budget" => return control::extend_budget(id, rest),
        [command, id, flag, file] if command == "remark" && flag == "--file" => {
            return input::remark(id, file);
        }
        [command, id, rest @ ..] if command == "reply" => return input::reply(id, rest),
        [command, id] if command == "_worker" => {
            return with_resumed_project_level(id, || control::worker(id, None))
        }
        [command, id, rerun] if command == "_worker" => {
            return with_resumed_project_level(id, || control::worker(id, Some(rerun)))
        }
        _ => {}
    }
    if name == "verify" && registry::verify_entry::starts_run(&args[1..]) {
        let given = args
            .windows(2)
            .find(|pair| pair[0] == "--args")
            .map(|pair| read_args(&pair[1]))
            .transpose()?;
        let repo = given
            .as_ref()
            .and_then(|value| value["repo"].as_str())
            .or_else(|| {
                args.windows(2)
                    .find(|pair| pair[0] == "--repo")
                    .map(|pair| pair[1].as_str())
            })
            .unwrap_or(".");
        let level = match resolve_project_level(explicit, std::path::Path::new(repo)) {
            Ok(level) => level,
            Err(exit) => return Ok(exit),
        };
        return zodchi_flow_engine::journal::with_project_level(level, || {
            entry
                .and_then(|entry| entry.special)
                .and_then(|special| special(&args[1..]))
                .expect("verify special")
        });
    }
    if video_research_start(name, &args[1..]) {
        let given = read_args(&args[3])?;
        let repo = given["repo"].as_str().unwrap_or(".");
        let level = match resolve_project_level(explicit, std::path::Path::new(repo)) {
            Ok(level) => level,
            Err(exit) => return Ok(exit),
        };
        return zodchi_flow_engine::journal::with_project_level(level, || {
            entry
                .and_then(|entry| entry.special)
                .and_then(|special| special(&args[1..]))
                .expect("video research special")
        });
    }
    if let Some(result) = entry
        .and_then(|entry| entry.special)
        .and_then(|special| special(&args[1..]))
    {
        return result;
    }
    if registry::catalog_entry(name).is_none() {
        return fail(format!(
            "No workflow {name:?} in zodchi flow. Run zodchi flow list for the catalog.\n{USAGE}"
        ));
    }
    let RunOptions {
        file,
        resume,
        resume_approval,
        rerun,
        detach,
        dry_run,
        notify_origin,
    } = run_options(&args[1..])?;
    if notify_origin && name != "code-package" {
        return fail("--notify-origin is only available for code-package.");
    }
    let given = file.map(read_args).transpose()?;
    let approval = resume_approval.map(read_args).transpose()?;
    match (resume, given) {
        (Some(id), given) => with_resumed_project_level(id, || {
            let pinned = if name == "code-package" {
                codex_origin::guard_resume(
                    &zodchi_core::config::Config::new(None)?.home,
                    id,
                    notify_origin,
                )?
            } else {
                false
            };
            let mut exit = control::resume_with_approval(
                name,
                id,
                given.as_ref(),
                approval.as_ref(),
                rerun,
                detach,
            )?;
            if pinned && exit.code == 0 && exit.result["status"] == "submitted" {
                exit.result["notifications"] = json!("origin-pinned");
            }
            Ok(exit)
        }),
        (None, Some(given)) => {
            if rerun.is_some() {
                return fail("--rerun goes with --resume <run-id>");
            }
            if dry_run {
                let preview = preview.ok_or_else(|| GatewayError(unsupported_preview()))?;
                return preview(&given);
            }
            let repo = given["repo"].as_str().unwrap_or(".");
            let level = match resolve_project_level(explicit, std::path::Path::new(repo)) {
                Ok(level) => level,
                Err(exit) => return Ok(exit),
            };
            let launch = detach.then_some(control::launch_start as boundary::Launch);
            let execute = || {
                zodchi_flow_engine::journal::with_project_level(level, || {
                    registry::start(entry, &given, launch)
                })
            };
            let exit = if notify_origin {
                codex_origin::with_host(codex_origin::Proof::OptIn, |input, proof| {
                    codex_origin::start(input, proof, execute)
                })?
            } else {
                execute()?
            };
            Ok(cleanup::after_run(exit))
        }
        (None, None) => fail(USAGE),
    }
}

fn take_project_level(
    tail: &[String],
) -> Result<(
    Vec<String>,
    Option<zodchi_flow_engine::journal::ProjectLevel>,
)> {
    let mut rest = Vec::new();
    let mut level = None;
    let mut words = tail.iter();
    while let Some(word) = words.next() {
        if word == "--level" {
            if level.is_some() {
                return fail("--level may be given only once.");
            }
            level = Some(
                words
                    .next()
                    .and_then(|name| zodchi_flow_engine::journal::ProjectLevel::from_name(name))
                    .ok_or_else(|| {
                        GatewayError(
                            "--level: expected prototype, working, production, or enterprise."
                                .into(),
                        )
                    })?,
            );
        } else {
            rest.push(word.clone());
            if matches!(
                word.as_str(),
                "--args" | "--resume" | "--resume-approval" | "--rerun" | "--repo" | "--only"
            ) {
                if let Some(value) = words.next() {
                    rest.push(value.clone());
                }
            }
        }
    }
    Ok((rest, level))
}

fn resolve_project_level(
    level: Option<zodchi_flow_engine::journal::ProjectLevel>,
    repo: &std::path::Path,
) -> std::result::Result<Option<zodchi_flow_engine::journal::ProjectLevel>, Exit> {
    if level.is_some() {
        return Ok(level);
    }
    zodchi_flow_engine::verify::checkout_project_level(repo).map_err(|error| Exit {
        code: 2,
        result: json!({ "refused": error.0 }),
    })
}

fn with_resumed_project_level<T>(id: &str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let config = zodchi_core::config::Config::new(None)?;
    let Ok((_, run)) = journal::Journal::open(&config.home, id) else {
        return operation();
    };
    let level = zodchi_flow_engine::journal::read_project_level(&run)?;
    zodchi_flow_engine::journal::with_project_level(level, operation)
}
