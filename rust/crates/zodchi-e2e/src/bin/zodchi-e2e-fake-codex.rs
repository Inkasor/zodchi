use std::{env, io, io::Write, process::ExitCode};

#[path = "fake_codex/gateway.rs"]
mod gateway;

fn main() -> ExitCode {
    let verb = env::args_os().nth(1);
    let result = match verb.as_deref().and_then(|verb| verb.to_str()) {
        Some("features") => io::stdout().write_all(b"image_generation\ncode_mode_host\n"),
        Some("app-server") => gateway::run(),
        _ => return ExitCode::from(2),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fake codex native: {error}");
            ExitCode::FAILURE
        }
    }
}
