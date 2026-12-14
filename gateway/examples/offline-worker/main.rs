//! A separate executable for offline worker scenarios. Never packaged.
#[path = "../../src/claude.rs"]
mod claude;
#[path = "../../src/cli.rs"]
mod cli;
#[path = "../../src/jobs.rs"]
mod jobs;
mod observations;
mod platform;
#[path = "../../src/process.rs"]
mod process;
#[path = "../../src/provider.rs"]
mod provider;
#[path = "../../src/queue.rs"]
mod queue;
#[path = "../../src/roles.rs"]
mod roles;
#[path = "../../src/store.rs"]
mod store;
pub type Res<T> = Result<T, String>;

fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let a: Vec<_> = std::env::args().skip(1).collect();
    if !std::path::Path::new("sandbox.json").is_file() {
        return ExitCode::from(2);
    }
    if a == ["--disable", "--config", "-"] {
        return platform::transport();
    }
    if a == ["observe"] {
        return observations::run();
    }
    if a.first().is_none_or(|s| s != "work") {
        return ExitCode::from(2);
    }
    cli::run()
}
