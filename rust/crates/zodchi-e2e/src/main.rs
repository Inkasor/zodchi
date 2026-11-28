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
                println!("[\"gateway-wait-keys-first-missing\"]");
                return;
            }
            "--bin-dir" => bin = args.next().map(PathBuf::from),
            "--out" => out = args.next().map(PathBuf::from),
            "--mutate" => mutation = args.next(),
            "--scratch-root" => scratch = args.next().map(PathBuf::from),
            _ => names.push(arg),
        }
    }
    if names != ["gateway-wait-keys-first-missing"] || bin.is_none() || out.is_none() {
        eprintln!("usage: zodchi-e2e --bin-dir DIR --out DIR [--mutate NAME] gateway-wait-keys-first-missing");
        process::exit(1);
    }
    if mutation
        .as_deref()
        .is_some_and(|m| !["order", "omit", "diagnostic", "cwd", "executable"].contains(&m))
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
    let result = scenarios::gateway_wait_keys::run(
        &bin,
        &out.unwrap(),
        mutation.as_deref(),
        scratch.as_deref(),
    );
    if let Err(e) = result {
        eprintln!("{e}");
        process::exit(if e.to_string().contains("STATUS_DLL_INIT_FAILED") {
            2
        } else {
            1
        });
    }
}
