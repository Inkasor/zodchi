//! The `zodchi` command: one call to a Codex model in a named role. Commands and options are those of the
//! reference gateway, so workflows and skills do not notice the replacement.

mod claude_channel;
#[cfg(test)]
mod claude_channel_tests;
mod claude_monitor;
#[cfg(test)]
mod claude_monitor_tests;
#[cfg(test)]
mod claude_monitor_wiring_tests;
mod expert;
mod release;

use serde_json::{json, Value};
use std::collections::{BTreeSet, HashSet};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use zodchi_core::config::{agent_requested, Config};
use zodchi_core::job::{self, compose_prompt, deliver, is_terminal, Request};
use zodchi_core::role::{load_role, roles, Overrides};
use zodchi_core::util::{fail, is_key, now_ms, parse_iso_ms, GatewayError, Result};
use zodchi_flow::SignIn;

const USAGE: &str = "Usage: zodchi <command> [options]
Run it inside the repository the call is for: jobs are stored in its .agent-tmp/gateway/<key>/.

  run      submit a job and wait for it        submit   submit and return at once
  expert   ask one or more independent experts
  wait     wait for a submitted job            job      print a job as it is now
  accept <key>  explicitly accept a terminal job (no model call)
  status <key> [<key>...] [--json]             print status and elapsed time in seconds for each key
  roles    the roles a call from this repository can name
  check    open the thread of a role and print its sandbox and MCP servers (no model call)
  account  every subscription in ~/.zodchi/accounts.json: sign-in, limits, credits (no model call)
  flow     run a workflow as code: zodchi flow <workflow> --args <file.json>
           zodchi flow list shows the installed catalog
           zodchi flow cleanup previews reclaimable storage (docs/cleanup.md)
  release  build, install or register a Zodchi distribution
  --usage  print the command, configuration and exit code reference as JSON

Job options (run, submit):
  --role <name|file.json>  what the call is: kind, mode, model, effort, frame, schema, tools
  --key <key>              idempotency key: the same key returns the same job and spends nothing
  --prompt <file>          the request
  --attach <file>          a text file appended to the prompt; repeatable
  --image <file>           an input image, PNG, JPEG or WebP; repeatable
  --provider codex|claude  Claude is a local subscription for one text expert call, with optional images
  --model <id>  --effort low|medium|high|xhigh|max|ultra  --timeout-min <n>   replace what the role says
  --keep-thread / --no-keep-thread   keep (or not) the Codex thread of a work call so --resume can continue it
  --resume <key>           continue the thread of an earlier work job that kept it
                           re-ask: zodchi run --resume <prior-key> --key <new-key> --prompt <file>
  --credits                let the call spend ChatGPT credits when every subscription's limit is used up
  --questions <file.json>  the questions of a decisions call; they replace those of the role
  --paid                   let a decisions call spend from the OpenAI API key
  --quiet                  submit only: print one line per job, <key> <status>
  submit --list <file.json>  submit the jobs in list order, using their keys, prompts and optional overrides
Result options (run, wait):
  --out <file>             copy the answer there: the image, the JSON by the schema of the role, or the text
  --wait-sec <n>           how long this command waits, default 540; the job goes on after that
  wait (--any | --all) (--list <file.json> [--keys a,b] | --keys a,b) [--wait-sec <n>]
                           wait for any or all selected jobs to finish and deliver successes to their list outputs
Expert options: --model <name> (repeatable) --prompt <file> [--effort <e>] [--attach <file> ...]
  [--frame <file>] [--schema <file>] [--out <file|directory>] [--key <key>] [--wait-sec <n>] [--detach]
Anywhere:
  --root <dir>             the repository, when the command is not run inside it
  --context <dir>          a non-Git project directory for local expert jobs, stored in the Zodchi home

Exit codes:
  0  success or approval
  1  command failure or wrong call
  2  not approved, another final status, or a bad status call
  3  sign-in required in agent mode (stderr error.kind sign-in)
  3  job still running (run, wait, job) or timed out waiting (flow wait)
Batch wait exits 3 if the condition timed out, otherwise 0 if every finished job succeeded or 2 if any did not.
A bad batch call or delivery error exits 1.
submit exits 0 once the job is stored or already exists.
status exits 0 when every key was read, 2 for an unknown key or a bad call.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Run,
    Expert,
    Submit,
    Wait,
    Job,
    Accept,
    Status,
    Work,
    Roles,
    Check,
    Account,
    Flow,
    Release,
    Help,
}

const COMMANDS: &[(&str, Command)] = &[
    ("run", Command::Run),
    ("expert", Command::Expert),
    ("submit", Command::Submit),
    ("wait", Command::Wait),
    ("job", Command::Job),
    ("accept", Command::Accept),
    ("status", Command::Status),
    ("work", Command::Work),
    ("roles", Command::Roles),
    ("check", Command::Check),
    ("account", Command::Account),
    ("flow", Command::Flow),
    ("release", Command::Release),
    ("help", Command::Help),
];
const HELP_ALIASES: [&str; 2] = ["--help", "-h"];

type Flags = &'static [(&'static str, &'static str)];
const CONFIG_FLAGS: Flags = &[("root", "directory"), ("context", "directory")];
const ROLE_FLAGS: Flags = &[
    ("role", "role-or-json-file"),
    ("model", "model"),
    ("effort", "effort"),
    ("timeout-min", "number"),
    ("questions", "json-file"),
];
const JOB_FLAGS: Flags = &[
    ("prompt", "file"),
    ("attach", "file"),
    ("image", "file"),
    ("provider", "provider"),
    ("keep-thread", "boolean"),
    ("no-keep-thread", "boolean"),
    ("resume", "job-key"),
    ("credits", "boolean"),
    ("paid", "boolean"),
];
const KEY_FLAG: Flags = &[("key", "job-key")];
const RESULT_FLAGS: Flags = &[("out", "file"), ("wait-sec", "seconds")];
const EXPERT_FLAGS: Flags = &[
    ("model", "model"),
    ("effort", "effort"),
    ("prompt", "file"),
    ("attach", "file"),
    ("frame", "file"),
    ("schema", "file"),
    ("detach", "boolean"),
];
const SUBMIT_FLAGS: Flags = &[("list", "json-file"), ("quiet", "boolean")];
const WAIT_FLAGS: Flags = &[
    ("all", "boolean"),
    ("any", "boolean"),
    ("list", "json-file"),
    ("keys", "job-key-list"),
];
const JSON_FLAG: &str = "json";
const STATUS_FLAGS: Flags = &[(JSON_FLAG, "boolean")];
const VERSION_FLAG: &str = "--version";
const USAGE_FLAG: &str = "--usage";
const COMMAND_FAILED: u8 = 1;
const NOT_APPROVED: u8 = 2;
const SIGN_IN_REQUIRED: u8 = 3;
const STILL_RUNNING: u8 = 3;

#[derive(Clone, Copy)]
enum ErrorKind {
    WrongCall,
    SignIn(SignIn),
    Limit,
    Refused,
    Infra,
    NotFound,
}

impl ErrorKind {
    fn details(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::WrongCall => ("wrong-call", "The command arguments are invalid.", "See zodchi --usage for the command and its flags."),
            Self::SignIn(SignIn::Codex) => ("sign-in", "A Codex subscription sign-in is required.", "Run codex login with CODEX_HOME set for the account, then retry."),
            Self::SignIn(SignIn::Claude) => ("sign-in", "A Claude subscription sign-in is required.", "Sign in through the Claude CLI, then retry."),
            Self::SignIn(SignIn::Server) => ("sign-in", "A subscription sign-in on the Flow server is required.", "Sign in on the configured Flow server. See docs/flow-server.md."),
            Self::SignIn(SignIn::ApiKey) => ("sign-in", "The API requires authentication.", "Check the OpenAI API key configured for this workflow."),
            Self::SignIn(SignIn::YouTube) => ("sign-in", "YouTube consent requires a controlling terminal.", "Run zodchi flow youtube-publish connect from a terminal to open the Google consent page."),
            Self::Limit => ("limit", "The usage limit was reached.", "Check the available limit before retrying."),
            Self::Refused => ("refused", "Zodchi refused the operation.", "Check the command requirements and any result on stdout."),
            Self::Infra => ("infra", "Zodchi could not complete the command.", "Run in a terminal with ZODCHI_AGENT unset to see the local diagnostic."),
            Self::NotFound => ("not-found", "The requested resource was not found.", "Check the requested key, run ID or input file."),
        }
    }

    fn gateway(error: &GatewayError) -> Self {
        // Older gateway APIs carry only human diagnostics. Classify known diagnostics at this boundary.
        let diagnostic = &error.0;
        let starts_with = |prefixes: &[&str]| {
            prefixes
                .iter()
                .any(|prefix| diagnostic.starts_with(*prefix))
        };
        if starts_with(&[
            "No job ",
            "No run ",
            "No live runs ",
            "No role ",
            "No Claude job ",
        ]) {
            Self::NotFound
        } else if starts_with(&[
            "--",
            "Usage: ",
            "Unexpected ",
            "Repeated option",
            "Invalid or repeated option",
            "Missing --",
            "Missing value for --",
            "No workflow ",
            "Not a run id:",
            "Invalid run ID.",
            "Budget additions must",
            "Reply needs ",
            "The args differ ",
            "The args ",
            "Run the gateway inside ",
            "wait needs ",
            "batch wait ",
            "Claude effort is ",
            "Claude gateway jobs use ",
            "A local gateway context ",
            "A decisions call needs ",
            "The prompt is empty ",
            "At most ",
            "The client list accepts ",
        ]) || diagnostic.contains("\nUsage: zodchi flow ")
        {
            Self::WrongCall
        } else if starts_with(&[
            "limited: ",
            "The limit of every subscription ",
            "The package budget for new model calls ",
        ]) {
            Self::Limit
        } else if (starts_with(&["Key "])
            && diagnostic.contains(" already belongs to a different request"))
            || starts_with(&["The provider blocked ", "The flow server refused "])
        {
            Self::Refused
        } else {
            Self::Infra
        }
    }
}

struct Failure {
    kind: ErrorKind,
    code: u8,
    diagnostic: Option<GatewayError>,
}

type CliResult<T> = std::result::Result<T, Failure>;

impl Failure {
    fn wrong_call(diagnostic: GatewayError, code: u8) -> Self {
        Self {
            kind: ErrorKind::WrongCall,
            code,
            diagnostic: Some(diagnostic),
        }
    }

    fn sign_in(provider: SignIn) -> Self {
        Self {
            kind: ErrorKind::SignIn(provider),
            code: SIGN_IN_REQUIRED,
            diagnostic: None,
        }
    }

    fn with_code(self, code: u8) -> Self {
        Self { code, ..self }
    }

    fn agent_error(&self) -> Value {
        let (kind, mut message, mut hint) = self.kind.details();
        if let Some(diagnostic) = self.diagnostic.as_ref() {
            if diagnostic.0 == expert::MODEL_DIAGNOSTIC {
                hint = expert::MODEL_DIAGNOSTIC;
            } else if diagnostic.0.starts_with("No job ") {
                hint = "Job keys are looked up in the repository of the current directory. Check the key or use --root <dir>.";
                if diagnostic.0.contains(" was submitted in ")
                    && diagnostic
                        .0
                        .ends_with("; run the command there or with --root <dir>.")
                {
                    message = &diagnostic.0;
                }
            }
        }
        json!({ "error": { "kind": kind, "message": message, "hint": hint, "exitCode": self.code } })
    }

    fn print(self, agent: bool) -> u8 {
        if agent {
            eprintln!("{}", self.agent_error());
        } else if let Some(diagnostic) = self.diagnostic {
            eprintln!("{diagnostic}");
        }
        self.code
    }
}

impl From<GatewayError> for Failure {
    fn from(diagnostic: GatewayError) -> Self {
        Self {
            kind: ErrorKind::gateway(&diagnostic),
            code: COMMAND_FAILED,
            diagnostic: Some(diagnostic),
        }
    }
}

impl Command {
    fn named(name: &str) -> Option<Self> {
        if HELP_ALIASES.contains(&name) {
            return Some(Self::Help);
        }
        COMMANDS
            .iter()
            .find(|(spelling, _)| *spelling == name)
            .map(|(_, command)| *command)
    }

    fn flag_groups(self) -> &'static [Flags] {
        match self {
            Self::Run => &[CONFIG_FLAGS, ROLE_FLAGS, KEY_FLAG, JOB_FLAGS, RESULT_FLAGS],
            Self::Expert => &[CONFIG_FLAGS, EXPERT_FLAGS, KEY_FLAG, RESULT_FLAGS],
            Self::Submit => &[CONFIG_FLAGS, ROLE_FLAGS, KEY_FLAG, JOB_FLAGS, SUBMIT_FLAGS],
            Self::Wait => &[CONFIG_FLAGS, KEY_FLAG, RESULT_FLAGS, WAIT_FLAGS],
            Self::Job | Self::Work => &[CONFIG_FLAGS, KEY_FLAG],
            Self::Accept => &[CONFIG_FLAGS],
            Self::Check => &[CONFIG_FLAGS, ROLE_FLAGS],
            Self::Status => &[CONFIG_FLAGS, STATUS_FLAGS],
            Self::Roles | Self::Account => &[CONFIG_FLAGS],
            Self::Flow | Self::Release | Self::Help => &[],
        }
    }

    fn flag_kind(self, name: &str) -> Option<&'static str> {
        self.flag_groups()
            .iter()
            .flat_map(|group| group.iter())
            .find(|(flag, _)| *flag == name)
            .map(|(_, kind)| *kind)
    }
}

fn usage() -> Value {
    let commands: Vec<_> = COMMANDS.iter().map(|&(name, command)| {
        match command {
            Command::Flow => zodchi_flow::usage(),
            Command::Release => release::usage(),
            _ => {
                let flags: Vec<_> = command.flag_groups().iter().flat_map(|group| group.iter())
                    .map(|&(name, kind)| json!({
                        "name": format!("--{name}"), "valueKind": kind,
                        "repeatable": matches!(name, "attach" | "image") || (command == Command::Expert && name == "model"),
                    }))
                    .collect();
                let mut entry = json!({ "name": name, "flags": flags, "subcommands": [] });
                if command == Command::Help {
                    entry["aliases"] = json!(HELP_ALIASES);
                }
                if command == Command::Work {
                    entry["internal"] = json!(true);
                }
                if command == Command::Accept {
                    entry["arguments"] = json!([{ "name": "key", "valueKind": "job-key", "required": true }]);
                }
                entry
            }
        }
    }).collect();
    let flags: Vec<_> = [VERSION_FLAG, USAGE_FLAG]
        .into_iter()
        .chain(HELP_ALIASES)
        .map(|name| json!({ "name": name, "valueKind": "boolean" }))
        .collect();
    let environment: BTreeSet<_> = zodchi_flow::environment_keys()
        .chain([
            "ZODCHI_HOME",
            "ZODCHI_ROLES",
            "ZODCHI_CODEX_BIN",
            zodchi_core::claude::ENV_BIN,
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "OPENAI_API_KEY",
            "SystemRoot",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "https_proxy",
            "http_proxy",
            "all_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
        ])
        .collect();
    json!({
        "flags": flags,
        "commands": commands,
        "environment": environment,
        "configFiles": [
            { "path": "~/.zodchi/flow.json", "keys": ["server", "tokenFile", "claude", "claudeExperts", "credits"] },
            { "path": "~/.zodchi/models.json", "keys": ["roles"] },
            { "path": ".zodchi/models.json", "keys": ["roles"] },
            { "path": "~/.zodchi/accounts.json", "keys": ["accounts", "accounts[].name", "accounts[].codexHome"] },
            { "path": "~/.zodchi/config.json", "keys": ["maxParallelJobs"] },
            { "path": "~/.zodchi/private-words.txt", "format": "one word or phrase per line" },
            { "path": ".zodchi/allowed-words.txt", "format": "one word or phrase per line" },
            { "path": ".zodchi/workflows.json", "keys": ["domains"] },
            { "path": ".zodchi/verify.json", "keys": ["setup", "checks", "verify", "cache", "env", "writerEnv", "writerBlockedTools", "tools", "full"] },
        ],
        "exitCodes": {
            "0": "success or approved",
            "1": "command failure or wrong call",
            "2": "not approved, another final status, or a bad status call",
            "3": {
                "sign-in": "sign-in required in agent mode (stderr error.kind sign-in)",
                "pending": "job still running (run, wait, job) or timed out waiting (flow wait)",
            },
        },
    })
}

#[derive(Clone, Default)]
struct Options {
    values: std::collections::HashMap<String, String>,
    attach: Vec<String>,
    image: Vec<String>,
    models: Vec<String>,
    switches: std::collections::HashSet<String>,
}

impl Options {
    fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }
    fn has(&self, name: &str) -> bool {
        self.switches.contains(name)
    }
}

fn parse(command: Option<Command>, args: &[String]) -> Result<Options> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let Some(name) = args[i].strip_prefix("--") else {
            return fail(format!("Unexpected argument: {}", args[i]));
        };
        let kind = command.and_then(|command| command.flag_kind(name));
        if command == Some(Command::Expert) && kind.is_none() {
            return fail(format!("Unexpected expert option: --{name}"));
        }
        if command == Some(Command::Wait) && kind.is_none() {
            return fail(format!("Unexpected wait option: --{name}"));
        }
        if command == Some(Command::Wait)
            && matches!(name, "list" | "keys")
            && o.get(name).is_some()
        {
            return fail(format!("Repeated option: --{name}"));
        }
        // Generic job commands historically accepted the job switches even when they had no effect.
        if kind == Some("boolean") || JOB_FLAGS.contains(&(name, "boolean")) {
            o.switches.insert(name.to_string());
            i += 1;
            continue;
        }
        let Some(value) = args
            .get(i + 1)
            .filter(|v| command != Some(Command::Expert) || !v.starts_with("--"))
        else {
            return fail(format!("Unexpected argument: {}", args[i]));
        };
        match name {
            "attach" => o.attach.push(value.clone()),
            "image" => o.image.push(value.clone()),
            "model" if command == Some(Command::Expert) => o.models.push(value.clone()),
            _ => {
                o.values.insert(name.to_string(), value.clone());
            }
        }
        i += 2;
    }
    Ok(o)
}

// Follow the gateway parsers' argument boundaries so a help-looking value stays a value.
fn gateway_help(name: &str, command: Command, args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if HELP_ALIASES.contains(&arg.as_str()) {
            let mut text = if command == Command::Accept {
                format!("Usage: zodchi {name} <key> [options]\nExplicitly accept a terminal job; acceptance does not change its status.")
            } else {
                format!("Usage: zodchi {name} [options]")
            };
            let mut section = "";
            let mut header = None;
            for line in USAGE.lines() {
                if matches!(
                    line,
                    "Job options (run, submit):" | "Result options (run, wait):" | "Anywhere:"
                ) || line.starts_with("Expert options:")
                {
                    section = if line.starts_with("Job options") {
                        "job"
                    } else if line.starts_with("Result options") {
                        "result"
                    } else if line.starts_with("Expert options") {
                        "expert"
                    } else {
                        "anywhere"
                    };
                    header = Some(line);
                    // The expert header also contains its first option descriptions.
                    if section != "expert" || command != Command::Expert {
                        continue;
                    }
                } else if line == "Exit codes:" {
                    break;
                }
                let include = match section {
                    "" => command == Command::Status && line.starts_with("  status "),
                    "job" => {
                        let option_line = line.starts_with("  --")
                            || (command == Command::Submit && line.starts_with("  submit --list "));
                        matches!(
                            command,
                            Command::Run
                                | Command::Submit
                                | Command::Wait
                                | Command::Job
                                | Command::Work
                                | Command::Check
                        ) && option_line
                            && line.split("--").skip(1).all(|part| {
                                let flag: String = part
                                    .chars()
                                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                                    .collect();
                                command.flag_kind(&flag).is_some()
                            })
                    }
                    "result" => {
                        matches!(command, Command::Run | Command::Wait)
                            && (line.starts_with("  --")
                                || (command == Command::Wait
                                    && (line.starts_with("  wait (")
                                        || line
                                            .starts_with("                           wait for "))))
                    }
                    "expert" => command == Command::Expert,
                    "anywhere" => line.starts_with("  --"),
                    _ => false,
                };
                if include {
                    if let Some(heading) = header.take() {
                        if heading != line {
                            text.push('\n');
                            text.push_str(heading);
                        }
                    }
                    text.push('\n');
                    text.push_str(line);
                }
                if command == Command::Run && line.trim_start().starts_with("re-ask:") {
                    text.push('\n');
                    text.push_str(line);
                }
            }
            return Some(text);
        }
        let kind = arg
            .strip_prefix("--")
            .and_then(|flag| command.flag_kind(flag));
        if command == Command::Status || command == Command::Accept {
            if kind == Some("directory") {
                // Status accepts -h as a directory, but rejects a value beginning with --.
                if args
                    .get(i + 1)
                    .is_none_or(|value| value.is_empty() || value.starts_with("--"))
                {
                    return None;
                }
                i += 2;
            } else if kind == Some("boolean") || is_key(arg) {
                i += 1;
            } else {
                return None;
            }
        } else {
            let flag = arg.strip_prefix("--")?;
            kind?;
            if kind == Some("boolean") || JOB_FLAGS.contains(&(flag, "boolean")) {
                i += 1;
            } else {
                let value = args.get(i + 1)?;
                if command == Command::Expert && value.starts_with("--") {
                    return None;
                }
                i += 2;
            }
        }
    }
    None
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn agent_wait_reports_the_repository_of_an_indexed_job() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = |name: &str| {
            let root = temp.path().join(name);
            std::fs::create_dir_all(&root).unwrap();
            assert!(std::process::Command::new("git")
                .arg("init")
                .arg("-q")
                .arg(&root)
                .status()
                .unwrap()
                .success());
            std::fs::write(root.join(".gitignore"), ".agent-tmp/\n").unwrap();
            Config {
                jobs_dir: Some(root.join(".agent-tmp/gateway")),
                root: Some(root),
                home: home.clone(),
                roles_dir: home.clone(),
                codex_bin: temp.path().join("unused"),
                accounts: vec![],
                max_parallel_jobs: 1,
                standalone: false,
            }
        };
        let first = config("first");
        let second = config("second");
        let request = Request {
            key: "elsewhere".into(),
            role: json!({ "name": "expert", "mode": "expert", "kind": "text", "model": "model", "effort": "medium" }),
            prompt: "hello".into(),
            images: vec![],
            credits: false,
            paid: false,
            resume: None,
            keep_thread: None,
            fingerprint: None,
        };
        job::submit(&first, &request, false).unwrap();
        let failure = Failure::from(job::wait(&second, "elsewhere", Duration::ZERO).unwrap_err());
        let output = failure.agent_error();
        assert_eq!(output["error"]["kind"], "not-found");
        assert_eq!(output["error"]["exitCode"], 1);
        let message = output["error"]["message"].as_str().unwrap();
        assert!(message.contains(&first.root.as_ref().unwrap().display().to_string()));
        assert!(message.contains("--root <dir>"));
        let missing = Failure::from(job::job(&second, "missing").unwrap_err()).agent_error();
        assert_eq!(missing["error"]["kind"], "not-found");
        assert!(missing["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("repository of the current directory"));
    }

    #[test]
    fn option_looking_values_remain_valid_for_other_commands() {
        let args = vec!["--prompt".to_string(), "--notes.md".to_string()];
        assert_eq!(
            parse(Some(Command::Submit), &args).unwrap().get("prompt"),
            Some("--notes.md")
        );
        assert!(parse(Some(Command::Expert), &args).is_err());
    }

    #[test]
    fn submit_help_uses_all_flags_from_usage() {
        let entry = usage()["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == "submit")
            .unwrap()
            .clone();
        for alias in HELP_ALIASES {
            let args = vec!["submit".to_string(), alias.to_string()];
            assert!(matches!(main_inner(&args, false), Ok(0)));
            let text = gateway_help("submit", Command::Submit, &args[1..]).unwrap();
            for flag in entry["flags"].as_array().unwrap() {
                let flag = flag["name"].as_str().unwrap();
                assert!(text.contains(flag), "missing {flag} from {text}");
            }
        }
    }

    #[test]
    fn gateway_help_keeps_options_in_their_own_sections() {
        for alias in HELP_ALIASES {
            let args = vec![alias.to_string()];
            for (name, command) in [
                ("submit", Command::Submit),
                ("job", Command::Job),
                ("work", Command::Work),
            ] {
                let text = gateway_help(name, command, &args).unwrap();
                assert!(text.contains("Job options (run, submit):"));
                assert!(text.contains("--key"));
                for unrelated in ["--frame", "--detach", "Expert options:", "wait (--any"] {
                    assert!(
                        !text.contains(unrelated),
                        "{name} includes {unrelated}: {text}"
                    );
                }
            }
            let expert = gateway_help("expert", Command::Expert, &args).unwrap();
            assert!(expert.contains("Expert options:"));
            assert!(expert.contains("--frame"));
            assert!(!expert.contains("Job options (run, submit):"));
            assert!(!expert.contains("wait (--any"));
            let wait = gateway_help("wait", Command::Wait, &args).unwrap();
            assert!(wait.contains("Result options (run, wait):"));
            assert!(wait.contains("wait (--any | --all)"));
            assert!(wait.contains("wait for any or all selected jobs"));
            let run = gateway_help("run", Command::Run, &args).unwrap();
            assert!(!run.contains("--quiet"));
            assert!(!run.contains("wait (--any"));
        }
    }

    #[test]
    fn gateway_help_preserves_values_and_unknown_errors() {
        for alias in HELP_ALIASES {
            let args = vec!["--prompt".to_string(), alias.to_string()];
            assert!(gateway_help("submit", Command::Submit, &args).is_none());
            assert_eq!(
                parse(Some(Command::Submit), &args).unwrap().get("prompt"),
                Some(alias)
            );
            let args = vec![
                "submit".into(),
                "--unknown".into(),
                "value".into(),
                alias.into(),
            ];
            assert!(gateway_help("submit", Command::Submit, &args[1..]).is_none());
            let failure = match main_inner(&args, false) {
                Err(failure) => failure,
                Ok(code) => panic!("unknown option followed by {alias} returned {code}"),
            };
            assert_ne!(failure.code, 0);
            assert!(failure
                .diagnostic
                .unwrap()
                .0
                .starts_with("Unexpected argument:"));

            let args = vec![
                "submit".into(),
                "--prompt".into(),
                "value".into(),
                alias.into(),
            ];
            assert!(gateway_help("submit", Command::Submit, &args[1..]).is_some());
            assert!(matches!(main_inner(&args, false), Ok(0)));
        }
        let args = vec!["--quiet".to_string(), "--help".to_string()];
        assert!(gateway_help("submit", Command::Submit, &args).is_some());
        let args = vec!["--unknown".to_string()];
        assert!(gateway_help("submit", Command::Submit, &args).is_none());
        assert_eq!(
            parse(Some(Command::Submit), &args).err().unwrap().0,
            "Unexpected argument: --unknown"
        );
    }

    #[test]
    fn gateway_commands_offer_their_own_help() {
        for &(name, command) in COMMANDS {
            if matches!(command, Command::Flow | Command::Release | Command::Help) {
                continue;
            }
            for alias in HELP_ALIASES {
                let args = vec![name.to_string(), alias.to_string()];
                assert!(matches!(main_inner(&args, false), Ok(0)), "{name} {alias}");
                let text = gateway_help(name, command, &args[1..]).unwrap();
                assert!(text.starts_with(&format!("Usage: zodchi {name} ")));
            }
        }
        for alias in HELP_ALIASES {
            let args = vec!["release".to_string(), alias.to_string()];
            assert!(matches!(main_inner(&args, false), Ok(0)));
        }
    }

    #[test]
    fn resume_acceptance_and_suspect_use_the_gateway_contract() {
        let root = std::env::current_dir()
            .unwrap()
            .join(".agent-tmp")
            .join(format!("cli-resume-{}-{}", std::process::id(), now_ms()));
        let jobs = root.join("jobs");
        let prior = jobs.join("prior");
        std::fs::create_dir_all(&prior).unwrap();
        let cfg = Config {
            root: None,
            jobs_dir: Some(jobs.clone()),
            home: root.clone(),
            roles_dir: root.clone(),
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        let previous = json!({
            "key": "prior", "status": "suspect", "mode": "work", "keepThread": true,
            "threadId": "thread-1", "account": "account-1",
            "result": { "text": "What task?" },
            "suspectReason": { "rule": "short_question_after_work", "commands": 20, "characters": 10 },
            "executionSettings": {
                "role": { "name": "worker", "mode": "work", "kind": "text", "model": "model-1",
                          "effort": "medium", "sandbox": "read-only" },
                "credits": true, "paid": false, "keepThread": true
            }
        });
        std::fs::write(prior.join("final.json"), previous.to_string()).unwrap();
        let prompt = root.join("prompt.md");
        std::fs::write(&prompt, "Continue the task").unwrap();
        let options = |key: &str, predecessor: &str| {
            let mut o = Options::default();
            o.values.insert("key".into(), key.into());
            o.values.insert("resume".into(), predecessor.into());
            o.values
                .insert("prompt".into(), prompt.to_string_lossy().into_owned());
            o
        };
        let args = vec![
            "--resume".into(),
            "prior".into(),
            "--key".into(),
            "next".into(),
            "--prompt".into(),
            prompt.to_string_lossy().into_owned(),
            "--wait-sec".into(),
            "0".into(),
        ];
        let o = parse(Some(Command::Run), &args).unwrap();
        let req = request(&cfg, &o).unwrap();
        assert_eq!(req.role, json!({}));
        assert!(req.credits);
        assert!(matches!(
            run_command(&cfg, &o, false, false),
            Ok(STILL_RUNNING)
        ));
        let created = job::job(&cfg, "next").unwrap();
        assert_eq!(created["resumedFrom"], "prior");
        assert_eq!(created["keepThread"], true);
        let stored: Value =
            serde_json::from_slice(&std::fs::read(jobs.join("next").join("request.json")).unwrap())
                .unwrap();
        assert_eq!(stored["resume"]["threadId"], "thread-1");
        assert_eq!(stored["role"]["model"], "model-1");
        assert_eq!(stored["role"]["effort"], "medium");
        assert_eq!(stored["role"]["sandbox"], "read-only");
        assert_eq!(stored["prompt"], "Continue the task\n");
        assert_eq!(stored["credits"], true);
        assert!(matches!(
            run_command(&cfg, &o, false, false),
            Ok(STILL_RUNNING)
        ));
        assert_eq!(std::fs::read_dir(&jobs).unwrap().count(), 2);
        assert!(job::job(&cfg, "prior").unwrap()["acceptedAt"].is_null());

        let mut overridden = options("override", "prior");
        overridden.values.insert("effort".into(), "high".into());
        let req = request(&cfg, &overridden).unwrap();
        job::submit(&cfg, &req, false).unwrap();
        assert_eq!(
            job::job_settings(&cfg, "override").unwrap()["role"]["effort"],
            "high"
        );

        assert!(is_terminal("suspect"));
        assert_eq!(report_code(&previous), NOT_APPROVED);
        let waited = job::wait(&cfg, "prior", Duration::ZERO).unwrap();
        assert_eq!(report_code(&waited), NOT_APPROVED);
        assert_eq!(waited["suspectReason"]["commands"], 20);
        let first = job::accept(&cfg, "prior").unwrap();
        assert!(first["acceptedAt"].as_str().is_some());
        assert_eq!(first["status"], "suspect");
        assert_eq!(job::accept(&cfg, "prior").unwrap(), first);
        assert_eq!(first["result"], previous["result"]);
        assert_eq!(first["threadId"], "thread-1");
        assert!(accept_args(&["prior".into()]).is_ok());
        assert!(accept_args(&["../bad".into()]).is_err());
        assert!(gateway_help("accept", Command::Accept, &["--help".into()])
            .unwrap()
            .contains("accept <key>"));

        assert!(request(&cfg, &options("missing", "absent")).is_err());
        assert!(request(&cfg, &options("bad/key", "prior")).is_err());
        let mut ineligible = previous.clone();
        ineligible["status"] = json!("failed");
        std::fs::write(prior.join("final.json"), ineligible.to_string()).unwrap();
        let rejected = request(&cfg, &options("rejected", "prior")).unwrap();
        assert!(job::submit(&cfg, &rejected, false).is_err());
        assert!(!jobs.join("rejected").exists());
        assert!(!jobs.join("missing").exists());
        let mut no_thread = previous.clone();
        no_thread["threadId"] = Value::Null;
        std::fs::write(prior.join("final.json"), no_thread.to_string()).unwrap();
        let rejected = request(&cfg, &options("no-thread", "prior")).unwrap();
        assert!(job::submit(&cfg, &rejected, false).is_err());
        assert!(!jobs.join("no-thread").exists());
        let mut no_settings = previous.clone();
        no_settings["executionSettings"] = Value::Null;
        std::fs::write(prior.join("final.json"), no_settings.to_string()).unwrap();
        assert!(request(&cfg, &options("no-settings", "prior")).is_err());
        assert!(!jobs.join("no-settings").exists());
        std::fs::remove_dir_all(&prior).unwrap();
        assert!(!submit_one(&cfg, &o, false).unwrap().2);
        std::fs::remove_dir_all(root).unwrap();
    }
}

fn read_file(file: &str, what: &str) -> Result<Vec<u8>> {
    std::fs::read(file).map_err(|_| GatewayError(format!("Cannot read {what}: {file}")))
}

fn role(cfg: &Config, o: &Options) -> Result<Value> {
    let questions = match o.get("questions") {
        Some(file) => Some(
            serde_json::from_slice(&read_file(file, "the questions")?)
                .map_err(|_| GatewayError(format!("The questions are not JSON: {file}")))?,
        ),
        None => None,
    };
    let timeout_min = match o.get("timeout-min") {
        Some(t) => Some(
            t.parse::<f64>()
                .map_err(|_| GatewayError(format!("--timeout-min is a number: {t}")))?,
        ),
        None => None,
    };
    load_role(
        cfg,
        o.get("role").unwrap_or(""),
        &Overrides {
            model: o.get("model").map(String::from),
            effort: o.get("effort").map(String::from),
            timeout_min,
            questions,
        },
    )
}

// A resume supplies only explicit role overrides; core merges them into the stored role.
fn resume_role(cfg: &Config, o: &Options) -> Result<Value> {
    if o.get("role").is_some() {
        return role(cfg, o);
    }
    let mut overrides = serde_json::Map::new();
    for name in ["model", "effort"] {
        if let Some(value) = o.get(name) {
            overrides.insert(name.into(), json!(value));
        }
    }
    if let Some(value) = o.get("timeout-min") {
        let minutes = value
            .parse::<f64>()
            .map_err(|_| GatewayError(format!("--timeout-min is a number: {value}")))?;
        if !minutes.is_finite() {
            return fail("--timeout-min must be finite");
        }
        overrides.insert("timeoutMin".into(), json!(minutes));
    }
    if let Some(file) = o.get("questions") {
        let questions: Value = serde_json::from_slice(&read_file(file, "the questions")?)
            .map_err(|_| GatewayError(format!("The questions are not JSON: {file}")))?;
        overrides.insert("questions".into(), questions);
    }
    Ok(Value::Object(overrides))
}

fn request(cfg: &Config, o: &Options) -> Result<Request> {
    let Some(prompt) = o.get("prompt") else {
        return fail("--prompt <file> is required");
    };
    if o.has("keep-thread") && o.has("no-keep-thread") {
        return fail("--keep-thread and --no-keep-thread exclude each other");
    }
    let (role, credits, paid) = if let Some(previous) = o.get("resume") {
        let key = o.get("key").unwrap_or("");
        if !is_key(key) || !is_key(previous) {
            return fail("--resume and --key require valid job keys");
        }
        // A replay can use its own settings even after the predecessor is reclaimed.
        let settings_key = match job::job(cfg, key) {
            Ok(existing) if existing["resumedFrom"].as_str() == Some(previous) => key,
            _ => previous,
        };
        let settings = job::job_settings(cfg, settings_key)?;
        if !settings["role"].is_object() {
            return fail(format!("Job {settings_key} has no stored role."));
        }
        let inherited_credits = settings["credits"].as_bool().ok_or_else(|| {
            GatewayError(format!("Job {settings_key} has no stored credits setting."))
        })?;
        let inherited_paid = settings["paid"].as_bool().ok_or_else(|| {
            GatewayError(format!("Job {settings_key} has no stored paid setting."))
        })?;
        (
            resume_role(cfg, o)?,
            o.has("credits") || inherited_credits,
            o.has("paid") || inherited_paid,
        )
    } else {
        (role(cfg, o)?, o.has("credits"), o.has("paid"))
    };
    let mut attachments = Vec::new();
    for file in &o.attach {
        attachments.push((file.replace('\\', "/"), read_file(file, "the attachment")?));
    }
    let text = String::from_utf8_lossy(&read_file(prompt, "the prompt")?).into_owned();
    Ok(Request {
        key: o.get("key").unwrap_or("").to_string(),
        role,
        prompt: compose_prompt(&text, &attachments)?,
        images: o
            .image
            .iter()
            .map(|f| read_file(f, "the image"))
            .collect::<Result<_>>()?,
        credits,
        paid,
        resume: o.get("resume").map(String::from),
        keep_thread: if o.has("keep-thread") {
            Some(true)
        } else if o.has("no-keep-thread") {
            Some(false)
        } else {
            None
        },
        fingerprint: None,
    })
}

fn provider(options: &Options) -> Result<&str> {
    match options.get("provider").unwrap_or("codex") {
        "codex" => Ok("codex"),
        "claude" if options.get("model").is_some() => Ok("claude"),
        "claude" => fail("--provider claude needs an explicit --model."),
        _ => fail("--provider must be codex or claude."),
    }
}

fn submit_one(
    cfg: &Config,
    options: &Options,
    spawn_worker: bool,
) -> Result<(Request, Value, bool)> {
    let req = request(cfg, options)?;
    let (current, created) = job::submit_for(cfg, &req, spawn_worker, provider(options)?)?;
    Ok((req, current, created))
}

fn read_list(file: &str) -> Result<Value> {
    serde_json::from_slice(&read_file(file, "the job list")?)
        .map_err(|error| GatewayError(format!("{file}: {error}")))
}

fn check_key<'a>(key: &'a str, seen: &mut HashSet<&'a str>, source: &str) -> Result<()> {
    if !is_key(key) {
        return fail(format!("{source}: invalid job key '{key}'"));
    }
    if !seen.insert(key) {
        return fail(format!("{source}: repeated job key '{key}'"));
    }
    Ok(())
}

fn list_entries<'a>(list: &'a Value, file: &str) -> Result<Vec<(&'a str, &'a Value)>> {
    let jobs = list["jobs"]
        .as_array()
        .ok_or_else(|| GatewayError(format!("{file}: jobs must be an array")))?;
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(jobs.len());
    for entry in jobs {
        let key = entry["key"]
            .as_str()
            .ok_or_else(|| GatewayError(format!("{file}: every job needs a key")))?;
        check_key(key, &mut seen, file)?;
        entries.push((key, entry));
    }
    Ok(entries)
}

fn string_field<'a>(entry: &'a Value, field: &str, context: &str) -> Result<Option<&'a str>> {
    entry
        .get(field)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| GatewayError(format!("{context}: {field} must be a string")))
        })
        .transpose()
}

// Match exactly the numbered filenames produced by deliver, including stems with dots and extensionless outputs.
fn image_sibling(base: &Path, candidate: &Path) -> bool {
    if base.parent() != candidate.parent() {
        return false;
    }
    let stem = base.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
    let extension = base
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    let number = candidate
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|name| name.strip_suffix(&extension))
        .and_then(|name| name.strip_prefix(stem))
        .and_then(|suffix| suffix.strip_prefix('-'));
    number.is_some_and(|n| {
        !n.is_empty() && !n.starts_with('0') && n != "1" && n.bytes().all(|b| b.is_ascii_digit())
    })
}

struct Destination {
    key: String,
    absolute: PathBuf,
    folded: PathBuf,
    image: bool,
}

fn check_destination(
    previous: &mut Vec<Destination>,
    key: &str,
    out: &str,
    image: bool,
) -> Result<()> {
    let absolute =
        std::path::absolute(out).map_err(|error| GatewayError(format!("{key}: {out}: {error}")))?;
    let mut folded = PathBuf::new();
    for component in absolute.components() {
        if component == std::path::Component::ParentDir {
            folded.pop();
        } else {
            folded.push(component.as_os_str().to_string_lossy().to_lowercase());
        }
    }
    for other in previous.iter() {
        let overlap =
            if other.folded == folded || (other.image && image_sibling(&other.folded, &folded)) {
                &absolute
            } else if image && image_sibling(&folded, &other.folded) {
                &other.absolute
            } else {
                continue;
            };
        return fail(format!(
            "{} and {key} both write {}",
            other.key,
            overlap.display()
        ));
    }
    previous.push(Destination {
        key: key.to_owned(),
        absolute,
        folded,
        image,
    });
    Ok(())
}

fn submit_list(cfg: &Config, options: &Options) -> Result<u8> {
    let provider = provider(options)?;
    let file = options.get("list").unwrap();
    for name in ["key", "prompt", "resume", "questions"] {
        if options.get(name).is_some() {
            return fail(format!("{file}: --list excludes --{name}"));
        }
    }
    if !options.attach.is_empty() || !options.image.is_empty() {
        return fail(format!("{file}: --list excludes --attach and --image"));
    }
    let list = read_list(file)?;
    if let Some(object) = list.as_object() {
        for name in object.keys() {
            if !matches!(name.as_str(), "role" | "jobs") {
                return fail(format!("{file}: unknown field '{name}'"));
            }
        }
    }
    let default_role = string_field(&list, "role", file)?.or(options.get("role"));
    let mut requests = Vec::new();
    let mut destinations = Vec::new();
    for (key, entry) in list_entries(&list, file)? {
        let mut options = options.clone();
        // list_entries already checked that this object has a string key.
        for name in entry.as_object().unwrap().keys() {
            if !matches!(
                name.as_str(),
                "key" | "prompt" | "role" | "attach" | "image" | "out"
            ) {
                return fail(format!("{key}: unknown field '{name}'"));
            }
        }
        options.values.insert("key".into(), key.into());
        if let Some(prompt) = string_field(entry, "prompt", key)? {
            options.values.insert("prompt".into(), prompt.into());
        }
        if let Some(role) = string_field(entry, "role", key)?.or(default_role) {
            options.values.insert("role".into(), role.into());
        }
        for (name, paths) in [
            ("attach", &mut options.attach),
            ("image", &mut options.image),
        ] {
            if let Some(value) = entry.get(name) {
                *paths = serde_json::from_value(value.clone()).map_err(|_| {
                    GatewayError(format!("{key}: {name} must be an array of paths"))
                })?;
            }
        }
        let req =
            request(cfg, &options).map_err(|error| GatewayError(format!("{key}: {error}")))?;
        if let Some(out) = string_field(entry, "out", key)? {
            check_destination(&mut destinations, key, out, req.role["kind"] == "image")?;
        }
        requests.push(req);
    }

    let mut jobs = Vec::new();
    for req in requests {
        let (current, created) = job::submit_for(cfg, &req, true, provider)
            .map_err(|error| GatewayError(format!("{}: {error}", req.key)))?;
        jobs.push(json!({ "key": req.key, "status": current["status"], "created": created }));
    }
    if options.has("quiet") {
        for row in jobs {
            println!(
                "{} {}",
                row["key"].as_str().unwrap(),
                row["status"].as_str().unwrap()
            );
        }
    } else {
        print(&json!({ "jobs": jobs }));
    }
    Ok(0)
}

fn wait_targets(options: &Options) -> Result<Vec<(String, Option<String>)>> {
    let mut selected = HashSet::new();
    let mut targets = Vec::new();
    if let Some(keys) = options.get("keys") {
        for key in keys.split(',') {
            check_key(key, &mut selected, "--keys")?;
            if options.get("list").is_none() {
                targets.push((key.to_owned(), None));
            }
        }
    }
    if let Some(file) = options.get("list") {
        let list = read_list(file)?;
        for (key, entry) in list_entries(&list, file)? {
            let out = string_field(entry, "out", key)?.map(String::from);
            if options.get("keys").is_none() || selected.remove(key) {
                targets.push((key.to_owned(), out));
            }
        }
        if let Some(keys) = options.get("keys") {
            for key in keys.split(',') {
                if selected.contains(key) {
                    return fail(format!("{file}: no entry for '{key}'"));
                }
            }
        }
    }
    if targets.is_empty() {
        return fail("batch wait needs at least one key");
    }
    Ok(targets)
}

fn elapsed_seconds(current: &Value) -> Option<u64> {
    current["createdAt"]
        .as_str()
        .and_then(parse_iso_ms)
        .map(|created| {
            let end = current["finishedAt"]
                .as_str()
                .and_then(parse_iso_ms)
                .unwrap_or_else(now_ms);
            ((end - created).max(0) / 1000) as u64
        })
}

fn wait_batch(cfg: &Config, options: &Options) -> Result<u8> {
    let all = options.has("all");
    if all == options.has("any") || (options.get("list").is_none() && options.get("keys").is_none())
    {
        return fail("wait needs one of --all or --any and a --list or --keys");
    }
    if options.get("key").is_some() || options.get("out").is_some() {
        return fail("batch wait excludes --key and --out");
    }
    let seconds = options
        .get("wait-sec")
        .unwrap_or("540")
        .parse::<u64>()
        .map_err(|_| GatewayError("--wait-sec must be a nonnegative integer".into()))?;
    let targets = wait_targets(options)?;
    let mut destinations = Vec::new();
    let mut keys = Vec::with_capacity(targets.len());
    for (key, out) in &targets {
        if let Some(out) = out {
            let current = job::job(cfg, key)?;
            check_destination(&mut destinations, key, out, current["kind"] == "image")?;
        }
        keys.push(key.clone());
    }
    let current = job::wait_many(cfg, &keys, all, Duration::from_secs(seconds))?;
    let mut jobs = Vec::new();
    let mut done = Vec::new();
    let mut pending = Vec::new();
    let mut failed = false;
    for ((key, out), job) in targets.iter().zip(current) {
        let status = job["status"].as_str().unwrap_or("");
        let mut written = Vec::new();
        if is_terminal(status) {
            done.push(key);
            if status == "succeeded" {
                if let Some(path) = out {
                    written = deliver(&job, Path::new(path))
                        .map_err(|error| GatewayError(format!("deliver {key}: {error}")))?;
                }
            } else {
                failed = true;
            }
        } else {
            pending.push(key);
        }
        let mut row = json!({ "key": key, "status": status, "elapsedSeconds": elapsed_seconds(&job), "written": written });
        if status == "suspect" {
            row["result"] = job["result"].clone();
            row["suspectReason"] = job["suspectReason"].clone();
        }
        jobs.push(row);
    }
    let timed_out = if all {
        !pending.is_empty()
    } else {
        done.is_empty()
    };
    print(
        &json!({ "mode": if all { "all" } else { "any" }, "jobs": jobs, "done": done, "pending": pending }),
    );
    Ok(if timed_out {
        STILL_RUNNING
    } else if failed {
        NOT_APPROVED
    } else {
        0
    })
}

fn print(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_default()
    );
}

fn report(current: &Value, extra: Value) -> u8 {
    let mut out = json!({ "job": current });
    if let (Some(m), Some(e)) = (out.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            m.insert(k.clone(), v.clone());
        }
    }
    print(&out);
    report_code(current)
}

fn report_code(current: &Value) -> u8 {
    match current.get("status").and_then(Value::as_str).unwrap_or("") {
        "succeeded" => 0,
        s if is_terminal(s) => NOT_APPROVED,
        _ => STILL_RUNNING,
    }
}

fn accept_args(args: &[String]) -> Result<(String, Options)> {
    let mut options = Options::default();
    let mut key = None;
    let mut i = 0;
    while i < args.len() {
        if let Some(name) = args[i].strip_prefix("--") {
            if !matches!(name, "root" | "context") || options.get(name).is_some() {
                return fail(format!("Unexpected accept option: --{name}"));
            }
            let value = args
                .get(i + 1)
                .filter(|v| !v.is_empty() && !v.starts_with("--"))
                .ok_or_else(|| GatewayError(format!("--{name} requires a directory")))?;
            options.values.insert(name.into(), value.clone());
            i += 2;
        } else {
            if key.is_some() || !is_key(&args[i]) {
                return fail("accept needs exactly one valid job key");
            }
            key = Some(args[i].clone());
            i += 1;
        }
    }
    Ok((
        key.ok_or_else(|| GatewayError("accept needs a job key".into()))?,
        options,
    ))
}

fn wait_and_report(
    cfg: &Config,
    o: &Options,
    key: &str,
    mut extra: Value,
    report_sign_in: bool,
) -> CliResult<u8> {
    let seconds: u64 = o
        .get("wait-sec")
        .map(|s| s.parse().unwrap_or(540))
        .unwrap_or(540);
    let done = job::wait(cfg, key, Duration::from_secs(seconds))?;
    if let Some(out) = o.get("out") {
        if done.get("status").and_then(Value::as_str) == Some("succeeded") {
            extra["written"] = json!(deliver(&done, Path::new(out))?);
        }
    }
    let code = report(&done, extra);
    if report_sign_in {
        if let Some(provider) = SignIn::for_job(&done) {
            return Err(Failure::sign_in(provider));
        }
    }
    Ok(code)
}

fn run_command(cfg: &Config, options: &Options, agent: bool, spawn_worker: bool) -> CliResult<u8> {
    let (req, _, created) = submit_one(cfg, options, spawn_worker)?;
    wait_and_report(cfg, options, &req.key, json!({ "created": created }), agent)
}

#[derive(Default)]
struct StatusOptions<'a> {
    root: Option<&'a Path>,
    context: Option<&'a Path>,
    json_output: bool,
    keys: Vec<&'a str>,
}

impl<'a> StatusOptions<'a> {
    fn parse(args: &'a [String]) -> Result<Self> {
        let mut options = Self::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let name = arg.strip_prefix("--");
            match name.and_then(|name| Command::Status.flag_kind(name)) {
                Some("boolean") if !options.json_output => options.json_output = true,
                Some("directory") if options.root.is_none() && options.context.is_none() => {
                    let Some(path) = args
                        .next()
                        .filter(|p| !p.is_empty() && !p.starts_with("--"))
                    else {
                        return fail(format!("{arg} needs a directory"));
                    };
                    if name == Some("root") {
                        options.root = Some(Path::new(path));
                    } else {
                        options.context = Some(Path::new(path));
                    }
                }
                _ if is_key(arg) => options.keys.push(arg),
                _ => return fail(format!("Unexpected status argument: {arg}")),
            }
        }
        if options.keys.is_empty() {
            return fail("Usage: zodchi status <key> [<key>...] [--json]");
        }
        Ok(options)
    }
}

fn status(args: &[String], agent: bool) -> CliResult<u8> {
    let StatusOptions {
        root,
        context,
        json_output,
        keys,
    } = StatusOptions::parse(args).map_err(|error| Failure::wrong_call(error, NOT_APPROVED))?;
    let cfg = Config::for_cli(root, context, agent)
        .map_err(|error| Failure::from(error).with_code(NOT_APPROVED))?;
    let mut rows = Vec::new();
    let mut failure = None;
    for key in keys {
        let current = match job::job(&cfg, key) {
            Ok(current) => current,
            Err(error) => {
                if !agent {
                    eprintln!("{error}");
                }
                failure.get_or_insert_with(|| Failure::from(error).with_code(NOT_APPROVED));
                continue;
            }
        };
        let state = current["status"].as_str().unwrap_or("");
        let elapsed = elapsed_seconds(&current);
        if json_output {
            rows.push(json!({ "key": key, "status": state, "elapsedSeconds": elapsed }));
        } else if let Some(seconds) = elapsed {
            println!("{key} {state} {seconds}s");
        } else {
            println!("{key} {state}");
        }
    }
    if json_output {
        print(&Value::Array(rows));
    }
    match failure {
        Some(failure) if agent => Err(failure),
        Some(_) => Ok(NOT_APPROVED),
        None => Ok(0),
    }
}

fn flow_command(
    home: &Path,
    args: &[String],
    mut host: Option<&mut claude_monitor::host::HostBinding>,
) -> Result<(zodchi_flow::Exit, Option<String>)> {
    let (mut exit, text) = claude_monitor::with_cli_owner(home, host.as_deref_mut(), || {
        zodchi_flow::terminal_cli(args)
    })?;
    if args.iter().any(|arg| arg == "--detach") {
        claude_monitor::mark_owner_delivery(home, host, &mut exit.result);
    }
    Ok((exit, text))
}
fn main_inner(args: &[String], agent: bool) -> CliResult<u8> {
    if let Some(code) = release::route(args, agent)? {
        return Ok(code);
    }
    if args.first().map(String::as_str) == Some("claude-monitor") {
        return Ok(claude_monitor::run(&args[1..])?);
    }
    let Some(name) = args.first() else {
        println!("{USAGE}");
        return Ok(0);
    };
    if matches!(args, [flag] if flag == VERSION_FLAG) {
        println!("zodchi {}", env!("CARGO_PKG_VERSION"));
        return Ok(0);
    }
    if matches!(args, [flag] if flag == USAGE_FLAG) {
        print(&usage());
        return Ok(0);
    }
    let command = Command::named(name);
    if command == Some(Command::Release) {
        if matches!(&args[1..], [flag] if HELP_ALIASES.contains(&flag.as_str())) {
            // The release parser already owns its usage text.
            if let Err(diagnostic) = release::cli(&[]) {
                println!("{diagnostic}");
                return Ok(0);
            }
        }
        match release::cli(&args[1..])? {
            release::Output::Json(value) => print(&value),
            release::Output::Text(text) => println!("{text}"),
        }
        return Ok(0);
    }
    if command == Some(Command::Flow) {
        let flow_args = &args[1..];
        let home = std::env::var_os("ZODCHI_HOME")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| zodchi_core::config::user_home().join(".zodchi"));
        let mut host = if zodchi_flow::starts_run(flow_args) {
            claude_monitor::host::HostBinding::capture()
        } else {
            None
        };
        let (exit, text) = flow_command(&home, flow_args, host.as_mut()).map_err(|error| {
            if agent {
                if let Some(provider) = SignIn::for_gate(&error.0) {
                    return Failure::sign_in(provider);
                }
            }
            Failure::from(error)
        })?;
        if let Some(text) = text {
            println!("{text}");
        } else {
            print(&exit.result);
        }
        if agent {
            if let Some(provider) = zodchi_flow::sign_in_required(&args[1..], &exit) {
                return Err(Failure::sign_in(provider));
            }
        }
        return Ok(exit.code);
    }
    if let Some(command) = command.filter(|command| *command != Command::Help) {
        if let Some(text) = gateway_help(name, command, &args[1..]) {
            println!("{text}");
            return Ok(0);
        }
    }
    if command == Some(Command::Status) {
        return status(&args[1..], agent);
    }
    if command == Some(Command::Accept) {
        let (key, o) =
            accept_args(&args[1..]).map_err(|error| Failure::wrong_call(error, COMMAND_FAILED))?;
        let cfg = Config::for_cli(
            o.get("root").map(Path::new),
            o.get("context").map(Path::new),
            agent,
        )?;
        let accepted = job::accept(&cfg, &key)?;
        print(&json!({ "accepted": true, "job": accepted }));
        return Ok(0);
    }
    if agent && command.is_none() {
        return Err(Failure::wrong_call(
            GatewayError(USAGE.into()),
            COMMAND_FAILED,
        ));
    }
    let o =
        parse(command, &args[1..]).map_err(|error| Failure::wrong_call(error, COMMAND_FAILED))?;
    let cfg = Config::for_cli(
        o.get("root").map(Path::new),
        o.get("context").map(Path::new),
        agent,
    )?;
    match command {
        Some(Command::Expert) => expert::run(&cfg, &o, agent),
        Some(Command::Run) => run_command(&cfg, &o, agent, true),
        Some(Command::Submit) if o.get("list").is_some() => Ok(submit_list(&cfg, &o)?),
        Some(Command::Submit) => {
            let (req, current, created) = submit_one(&cfg, &o, true)?;
            if o.has("quiet") {
                println!("{} {}", req.key, current["status"].as_str().unwrap_or(""));
            } else {
                report(&current, json!({ "created": created }));
            }
            Ok(0)
        }
        Some(Command::Wait)
            if o.has("all")
                || o.has("any")
                || o.get("keys").is_some()
                || o.get("list").is_some() =>
        {
            Ok(wait_batch(&cfg, &o)?)
        }
        Some(Command::Wait) => {
            wait_and_report(&cfg, &o, o.get("key").unwrap_or(""), json!({}), false)
        }
        Some(Command::Job) => Ok(report(
            &job::job(&cfg, o.get("key").unwrap_or(""))?,
            json!({}),
        )),
        Some(Command::Work) => {
            job::work(&cfg, o.get("key").unwrap_or(""))?;
            Ok(0)
        }
        Some(Command::Roles) => {
            print(&Value::Array(roles(&cfg)));
            Ok(0)
        }
        Some(Command::Check) => {
            let result = job::check(&cfg, &role(&cfg, &o)?)?;
            print(&result);
            Ok(if result.get("ok") == Some(&json!(true)) {
                0
            } else {
                2
            })
        }
        Some(Command::Account) => {
            print(&job::account(&cfg));
            Ok(0)
        }
        Some(Command::Help) => {
            println!("{USAGE}");
            Ok(0)
        }
        None => {
            println!("{USAGE}");
            Ok(COMMAND_FAILED)
        }
        Some(Command::Release | Command::Flow | Command::Status | Command::Accept) => {
            unreachable!("handled before job parsing")
        }
    }
}

fn requests_status_json(args: &[String]) -> bool {
    args.first()
        .is_some_and(|name| Command::named(name) == Some(Command::Status))
        && args[1..]
            .iter()
            .any(|arg| arg.strip_prefix("--") == Some(JSON_FLAG))
}

fn main() -> ExitCode {
    if let Some(code) = zodchi_flow::journal::Journal::report_writer_tool_invocation() {
        return ExitCode::from(code);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["claude-channel", "stdio"] {
        return match claude_channel::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        };
    }
    let agent =
        agent_requested() || (!std::io::stdout().is_terminal() && requests_status_json(&args));
    match main_inner(&args, agent) {
        Ok(code) => ExitCode::from(code),
        Err(failure) => ExitCode::from(failure.print(agent)),
    }
}
