mod flow_world;
mod harness;
mod scenarios;

use std::{
    env, io,
    path::{Path, PathBuf},
    process,
};

enum Handler {
    Plain(fn(&Path, &Path, Option<&Path>) -> io::Result<()>),
    Mutable(fn(&Path, &Path, Option<&str>, Option<&Path>) -> io::Result<()>),
}

const SCENARIOS: &[(&str, Handler)] = &[
    (
        "gateway-wait-keys-first-missing",
        Handler::Mutable(scenarios::gateway_wait_keys::run),
    ),
    (
        "cli-status",
        Handler::Plain(scenarios::gateway_jobs::status),
    ),
    (
        "cli-submit-pipe",
        Handler::Plain(scenarios::gateway_jobs::pipe),
    ),
    (
        "gateway-batch-submit",
        Handler::Plain(scenarios::gateway_batch::submit),
    ),
    (
        "gateway-wait-many",
        Handler::Plain(scenarios::gateway_batch::wait_many),
    ),
    (
        "cli-parallel-jobs",
        Handler::Plain(scenarios::gateway_jobs::parallel),
    ),
    (
        "flow-wave-validate",
        Handler::Plain(scenarios::flow_wave::validate),
    ),
    (
        "flow-isolated-apply",
        Handler::Plain(scenarios::flow_isolated::apply),
    ),
    (
        scenarios::cli_commands::ID,
        Handler::Plain(scenarios::cli_commands::run),
    ),
];

fn main() {
    let mut args = env::args().skip(1);
    let mut bin = None;
    let mut out = None;
    let mut mutation = None;
    let mut scratch = None;
    let mut names = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list" => {
                println!(
                    "{}",
                    serde_json::to_string(
                        &SCENARIOS.iter().map(|(name, _)| *name).collect::<Vec<_>>()
                    )
                    .expect("scenario IDs are serializable")
                );
                return;
            }
            "--bin-dir" => bin = args.next().map(PathBuf::from),
            "--out" => out = args.next().map(PathBuf::from),
            "--mutate" => mutation = args.next(),
            "--scratch-root" => scratch = args.next().map(PathBuf::from),
            _ => names.push(arg),
        }
    }
    let scenario = match names.as_slice() {
        [name] => SCENARIOS.iter().find(|(id, _)| *id == name.as_str()),
        _ => None,
    };
    let (Some((_, handler)), Some(bin), Some(out)) = (scenario, bin, out) else {
        eprintln!("usage: zodchi-e2e --bin-dir DIR --out DIR [--mutate NAME] SCENARIO");
        process::exit(1);
    };
    if mutation
        .as_deref()
        .is_some_and(|m| !["order", "omit", "diagnostic", "cwd", "executable"].contains(&m))
        || (matches!(handler, Handler::Plain(_)) && mutation.is_some())
    {
        eprintln!("unknown mutation");
        process::exit(1);
    }
    let bin = if bin.is_absolute() {
        bin
    } else {
        env::current_dir().expect("current directory").join(bin)
    };
    let result = match handler {
        Handler::Plain(run) => run(&bin, &out, scratch.as_deref()),
        Handler::Mutable(run) => run(&bin, &out, mutation.as_deref(), scratch.as_deref()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        process::exit(if e.to_string().contains("STATUS_DLL_INIT_FAILED") {
            2
        } else {
            1
        });
    }
}
