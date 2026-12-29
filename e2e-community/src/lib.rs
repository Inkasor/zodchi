//! Acceptance scenarios of the Community edition.
// Assertions and fixture construction fail fast in acceptance scenarios.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unreachable,
    clippy::unwrap_used
)]

use std::{
    io::{self, Write},
    process::ExitCode,
};

pub type Case = (&'static str, fn());

pub mod ask;
mod boundary;
pub mod command;
pub mod find;
pub mod guard;
pub mod host;
pub mod hunks;
pub mod init;
pub mod install;
pub mod lint;
pub mod look;
pub mod model;
pub mod project;
pub mod recovery;
pub mod run;
pub mod sift;
pub mod slider;
pub mod split;
pub mod window;
pub mod world;

/// The scenarios of every module of this crate.
pub fn all() -> Vec<Case> {
    [
        ask::CASES,
        boundary::CASES,
        find::CASES,
        init::CASES,
        install::CASES,
        lint::CASES,
        look::CASES,
        command::CASES,
        hunks::CASES,
        run::CASES,
        sift::CASES,
        slider::CASES,
        split::CASES,
        project::CASES,
        recovery::CASES,
        guard::CASES,
        host::CASES,
        model::CASES,
        window::CASES,
        world::CASES,
    ]
    .concat()
}

/// Plays the role the arguments ask of the running program; None when they name no role.
pub fn child(arguments: &[String]) -> Option<ExitCode> {
    if arguments.first().is_some_and(|first| first == "analyze") {
        return Some(lint::fake(arguments));
    }
    let given: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let played = match given.as_slice() {
        ["--child", "check-clients"] => boundary::check_clients(),
        ["auth" | "-p", ..] if recovery::tool("claude") => boundary::claude(&given),
        ["app-server", ..] if recovery::tool("codex") => boundary::codex(&given),
        ["--child", "stage-analyzer"] => stage_runner("bsl-analyzer"),
        ["--child", "stage-cargo"] => stage_runner("cargo"),
        ["--child", "stage-foreign"] => stage_runner("npm").and_then(|_| stage_runner("pytest")),
        ["run", "test"] if recovery::tool("npm") => recovery::trial(),
        [] if recovery::tool("pytest") => recovery::trial(),
        ["--child", "patch", base] => recovery::patch(base),
        ["--child", "checking"] => recovery::checking(),
        ["--child", "observe"] => slider::observe(),
        ["--child", "readings"] => slider::readings(),
        ["build" | "clippy" | "fmt" | "test", ..] if recovery::tool("cargo") => recovery::trial(),
        // A failing program with more output than the report of a check keeps.
        ["--child", "loud"] => loud(),
        ["--child", "foreign"] => foreign(),
        // The program stands in for the Codex client, only for the witness behind `--`.
        ["sandbox", .., "--", _, "--witness", line, code] => witness(line, code),
        ["sandbox", .., "--", _, "--raw-witness", text] => io::stdout()
            .write_all(text.as_bytes())
            .map(|()| ExitCode::FAILURE),
        ["--child", "eof", ..] => eof(),
        ["--child", "stall"] => stall(),
        ["--child", "undo", project, locks] => world::interrupted(project, locks),
        _ => return None,
    };
    Some(match played {
        Ok(code) => code,
        // The exit code still tells when stderr is gone as well.
        Err(error) => match writeln!(io::stderr(), "proc child: {error}") {
            Ok(()) | Err(_) => ExitCode::from(95),
        },
    })
}

/// Stage in a separate process: another worker spawning a check can otherwise
/// inherit a writable descriptor until exec, making Linux reject the program
/// with ETXTBSY even after the staging thread has closed its own descriptor.
fn stage_runner(name: &str) -> io::Result<ExitCode> {
    use std::path::Path;
    let root = zodchi_disk::open_fleeting(Path::new(".")).map_err(std::io::Error::other)?;
    let program = std::fs::read(std::env::current_exe()?)?;
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    root.stage(Path::new(&file), &program, 0o755)
        .map_err(std::io::Error::other)?;
    Ok(ExitCode::SUCCESS)
}

/// A failing program that writes UTF-8 to one stream and a legacy code page to the other.
fn foreign() -> io::Result<ExitCode> {
    writeln!(io::stdout(), "Ошибка")?;
    io::stderr().write_all(host::LEGACY)?;
    Ok(ExitCode::from(3))
}

fn loud() -> io::Result<ExitCode> {
    writeln!(io::stdout(), "{}out-end", "a".repeat(3_000))?;
    writeln!(io::stderr(), "{}err-end", "é".repeat(3_000))?;
    Ok(ExitCode::from(3))
}

fn witness(line: &str, code: &str) -> io::Result<ExitCode> {
    writeln!(io::stdout(), "{line}")?;
    Ok(ExitCode::from(code.parse::<u8>().unwrap_or(2)))
}

fn eof() -> io::Result<ExitCode> {
    let mut out = io::stdout().lock();
    io::copy(&mut io::stdin().lock(), &mut out)?;
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn stall() -> io::Result<ExitCode> {
    let mut err = io::stderr();
    err.write_all(b"busy")?;
    err.flush()?;
    let mut out = io::stdout();
    out.write_all(b"ready\n")?;
    out.flush()?;
    loop {
        std::thread::park();
    }
}
