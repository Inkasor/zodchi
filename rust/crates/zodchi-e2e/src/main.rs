mod flow_world;
mod harness;
mod scenarios;

use std::{env, path::PathBuf, process};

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
                    "[\"gateway-wait-keys-first-missing\",\"cli-status\",\"cli-submit-pipe\",\"gateway-batch-submit\",\"gateway-wait-many\",\"cli-parallel-jobs\",\"flow-wave-validate\",\"flow-isolated-apply\"]"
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
    if names.len() != 1
        || ![
            "gateway-wait-keys-first-missing",
            "cli-status",
            "cli-submit-pipe",
            "gateway-batch-submit",
            "gateway-wait-many",
            "cli-parallel-jobs",
            "flow-wave-validate",
            "flow-isolated-apply",
        ]
        .contains(&names[0].as_str())
        || bin.is_none()
        || out.is_none()
    {
        eprintln!("usage: zodchi-e2e --bin-dir DIR --out DIR [--mutate NAME] SCENARIO");
        process::exit(1);
    }
    if mutation
        .as_deref()
        .is_some_and(|m| !["order", "omit", "diagnostic", "cwd", "executable"].contains(&m))
        || (names[0] != "gateway-wait-keys-first-missing" && mutation.is_some())
    {
        eprintln!("unknown mutation");
        process::exit(1);
    }
    let bin = bin.unwrap();
    let bin = if bin.is_absolute() {
        bin
    } else {
        env::current_dir().expect("current directory").join(bin)
    };
    let out = out.unwrap();
    let result = match names[0].as_str() {
        "cli-status" => scenarios::gateway_jobs::status(&bin, &out, scratch.as_deref()),
        "cli-submit-pipe" => scenarios::gateway_jobs::pipe(&bin, &out, scratch.as_deref()),
        "gateway-batch-submit" => scenarios::gateway_batch::submit(&bin, &out, scratch.as_deref()),
        "gateway-wait-many" => scenarios::gateway_batch::wait_many(&bin, &out, scratch.as_deref()),
        "cli-parallel-jobs" => scenarios::gateway_jobs::parallel(&bin, &out, scratch.as_deref()),
        "flow-wave-validate" => scenarios::flow_wave::validate(&bin, &out, scratch.as_deref()),
        "flow-isolated-apply" => scenarios::flow_isolated::apply(&bin, &out, scratch.as_deref()),
        _ => scenarios::gateway_wait_keys::run(&bin, &out, mutation.as_deref(), scratch.as_deref()),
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
