//! The start of zodchi-community: the process goes to `command`, its answer goes out.

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use zodchi_community::command::{self, Process};

/// The cancellation flag of the command; `install_handlers` takes no flag and does not set this one.
static CANCEL: AtomicBool = AtomicBool::new(false);

fn main() -> ExitCode {
    let (text, code) = run();
    match writeln!(std::io::stdout(), "{text}") {
        Ok(()) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    }
}

fn run() -> (String, u8) {
    // No request is asked again within an hour, and Claude Code pays twice for an hour of cache.
    std::env::set_var("FORCE_PROMPT_CACHING_5M", "1");
    if let Err(error) = zodchi_proc::install_handlers() {
        return fault(&error.to_string());
    }
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => return fault(&error.to_string()),
    };
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let process = Process {
        variables: std::env::vars_os().collect(),
        program,
        temporary: std::env::temp_dir(),
    };
    // Only patch reads standard input, within its own limit.
    let mut input = std::io::stdin().lock();
    command::start(&arguments, &process, &mut input, &CANCEL)
}

fn fault(reason: &str) -> (String, u8) {
    let answer = serde_json::json!({
        "ok": false,
        "place": "start",
        "reason": reason,
        "next": "try again",
    });
    (answer.to_string(), 1)
}
