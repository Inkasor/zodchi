mod claude;
mod jobs;
mod process;
mod provider;
mod queue;
mod roles;
mod store;

mod cli;
mod platform;

pub type Res<T> = Result<T, String>;

fn main() -> std::process::ExitCode {
    cli::run()
}
