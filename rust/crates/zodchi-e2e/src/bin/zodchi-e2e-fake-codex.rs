use std::{env, io, io::Write, path::Path, process::ExitCode};

#[path = "fake_codex/gateway.rs"]
mod gateway;

fn main() -> ExitCode {
    let verb = env::args_os().nth(1);
    // Ops-script installs copies of this fixture under the tool names it probes.
    let executable = env::current_exe().ok();
    let stem = executable
        .as_deref()
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str());
    match stem {
        Some("ops-fake-bash") => {
            println!("GNU bash, version fixture");
            return ExitCode::SUCCESS;
        }
        Some("sha256sum") => {
            println!("sha256sum (GNU coreutils) fixture");
            return ExitCode::SUCCESS;
        }
        Some("python" | "python3") => {
            if verb.as_deref() == Some(std::ffi::OsStr::new("--version")) {
                println!("Python 3.0 fixture");
                return ExitCode::SUCCESS;
            }
            eprintln!("No module named py_compile");
            return ExitCode::FAILURE;
        }
        _ => {}
    }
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
