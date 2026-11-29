use std::{env, io, io::Write, process::ExitCode};

#[path = "fake_codex/gateway.rs"]
mod gateway;

fn main() -> ExitCode {
    let verb = env::args_os().nth(1);
    let result = match verb.as_deref().and_then(|verb| verb.to_str()) {
        Some("features") => io::stdout()
            .write_all(b"image_generation\ncode_mode_host\n")
            .map_err(gateway::Error::from),
        Some("app-server") => gateway::run(),
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(gateway::Error::OutOfSlice(subject)) => {
            eprintln!("fake codex native: out of slice: {subject}");
            ExitCode::from(78)
        }
        Err(gateway::Error::Io(error)) => {
            eprintln!("fake codex native: {error}");
            ExitCode::FAILURE
        }
    }
}
