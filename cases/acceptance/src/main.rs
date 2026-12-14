//! Runs product commands on disposable projects. No external service is needed.

mod adaptive;
mod approval;
mod archive;
mod batchapply;
mod budget;
mod campaign;
mod choose;
mod claude;
mod client_paths;
mod continuous;
mod creation;
mod decisions;
mod demo;
mod dependencies;
mod digest;
mod distribution;
mod encode;
mod engine;
mod evidence;
mod frozen;
mod frozen_cases;
mod game;
mod gate;
mod geometry;
mod guide;
mod history;
mod homes;
mod installed;
mod lab;
mod limits;
mod looping;
mod message;
mod meter;
mod npm;
mod onboard;
mod patch;
mod persist_wire;
mod persistent;
mod personal;
mod pipes;
mod policy;
mod presentation;
mod profiles;
mod proof_args;
mod proposal;
mod provider;
mod rates;
mod recommend;
mod renames;
mod report;
mod role;
mod schedule;
mod schema;
mod scope;
mod selection;
mod skills;
mod slots;
mod staged;
mod timing;
mod tools;
mod transition;
mod turns;
mod unicode;
mod update;
mod verdict;
mod warm;
mod wire;
mod work;
mod wrapper;
mod youtube;

type Suite = (&'static str, u16, u16, fn());
const SUITES: &[Suite] = &[
    ("youtube", 1, 14, youtube::run),
    ("geometry", 15, 29, geometry::run),
    ("encode", 30, 34, encode::run),
    ("campaign", 35, 52, campaign::run),
    ("message", 53, 159, message::run),
    ("approval", 160, 169, approval::run),
    ("presentation", 170, 181, presentation::run),
    ("personal", 182, 196, personal::run),
    ("history", 197, 219, history::run),
    ("limits", 220, 228, limits::run),
    ("unicode", 229, 237, unicode::run),
    ("scope", 238, 244, scope::run),
    ("evidence", 245, 263, evidence::run),
    ("work", 264, 270, work::run),
    ("patch", 271, 283, patch::run),
    ("profiles", 284, 288, profiles::run),
    ("creation", 289, 298, creation::run),
    ("guide", 299, 308, guide::run),
    ("skills", 309, 333, skills::run),
    ("staged", 334, 345, staged::run),
    ("selection", 346, 350, selection::run),
    ("tools", 351, 364, tools::run),
    ("onboard", 365, 380, onboard::run),
    ("recommend", 381, 404, recommend::run),
    ("game", 405, 411, game::run),
    ("dependencies", 412, 418, dependencies::run),
    ("engine", 419, 428, engine::run),
    ("claude", 429, 441, claude::run),
    ("wire", 442, 446, wire::run),
    ("turns", 447, 451, turns::run),
    ("client_paths", 452, 454, client_paths::run),
    ("decisions", 455, 464, decisions::run),
    ("homes", 465, 466, homes::run),
    ("verdict", 467, 471, verdict::run),
    ("provider", 472, 474, provider::run),
    ("role", 475, 480, role::run),
    ("schema", 481, 488, schema::run),
    ("slots", 489, 490, slots::run),
    ("renames", 491, 493, renames::run),
    ("pipes", 531, 535, pipes::run),
    ("gate", 541, 559, gate::run),
    ("distribution", 560, 562, distribution::run),
    ("wrapper", 563, 572, wrapper::run),
    ("transition", 573, 576, transition::run),
    ("update", 577, 586, update::run),
    ("schedule", 587, 591, schedule::run),
    ("report", 592, 600, report::run),
    ("demo", 601, 602, demo::run),
    ("archive", 603, 605, archive::run),
    ("installed", 606, 607, installed::run),
    ("policy", 608, 611, policy::run),
    ("npm", 612, 613, npm::run),
    ("budget", 614, 614, budget::run),
    ("timing", 615, 616, timing::run),
    ("proposal", 617, 617, proposal::run),
    ("proof_args", 618, 619, proof_args::run),
    ("meter", 620, 621, meter::run),
    ("looping", 622, 624, looping::run),
    ("frozen", 625, 628, frozen::run),
    ("rates", 629, 630, rates::run),
    ("batchapply", 631, 632, batchapply::run),
    ("adaptive", 633, 636, adaptive::run),
    ("continuous", 637, 637, continuous::run),
    ("persistent", 638, 638, persistent::run),
    ("persist_wire", 639, 640, persist_wire::run),
    ("choose", 641, 642, choose::run),
    ("digest", 643, 645, digest::run),
    ("frozen_cases", 646, 646, frozen_cases::run),
    ("warm", 647, 647, warm::run),
];

use serde_json::{json, Value};
use std::process::{Command, ExitCode};

fn selected(name: &str, mode: &str) -> bool {
    match name {
        "installed" | "transition" | "update" | "schedule" => mode == "--package" && cfg!(windows),
        "archive" => mode == "--extracted",
        "demo" | "distribution" => mode == "--source" || mode == "--extracted",
        "wrapper" | "renames" => mode == "--source" && cfg!(windows),
        _ => mode == "--source",
    }
}

fn one(&(name, first, last, run): &Suite) -> Value {
    eprintln!("== {name} ==");
    let before = lab::starts();
    let result = std::panic::catch_unwind(|| {
        run();
        lab::report(name, first..=last)
    });
    let mut report = result.unwrap_or_else(|_| lab::partial(name));
    report["starts"] = json!(lab::starts() - before);
    report
}

fn isolated(name: &str) -> Value {
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(exe).arg(name).output().expect("run suite");
    let report = serde_json::from_slice::<Value>(&out.stdout).ok();
    let mut row = report
        .as_ref()
        .map(|x| x["suites"][0].clone())
        .unwrap_or_default();
    if !out.status.success() || row["suite"] != name {
        eprintln!(
            "{name} failed ({})\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        if row["suite"] != name {
            row = json!({"suite":name,"contracts":0,"starts":0,"scenarios":[]});
        }
        row["failed"] = json!(true);
    }
    eprintln!(
        "{name}: {} starts, {} scenarios",
        row["starts"],
        row["scenarios"].as_array().unwrap().len()
    );
    row
}

fn run_group(names: &[&str]) -> Vec<Value> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(3)
        .min(names.len());
    let mut rows = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut chunk = Vec::new();
                    while let Some(&name) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                        chunk.push(isolated(name));
                    }
                    chunk
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    rows.sort_by(|a, b| a["suite"].as_str().cmp(&b["suite"].as_str()));
    rows
}

fn main() -> ExitCode {
    lab::actor();
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args == ["--list"] {
        for &(name, start, end, _) in SUITES {
            println!("{name} {start}..{end}");
        }
        return ExitCode::SUCCESS;
    }
    let mut results = Vec::new();
    if args.is_empty()
        || (args.len() == 1 && matches!(args[0].as_str(), "--source" | "--extracted" | "--package"))
    {
        let mode = args.first().map_or("--source", String::as_str);
        let names: Vec<_> = SUITES
            .iter()
            .filter(|s| selected(s.0, mode))
            .map(|s| s.0)
            .collect();
        if names.is_empty() {
            eprintln!("no suites for {mode} on this platform");
            return ExitCode::from(2);
        }
        results = run_group(&names);
    } else {
        for name in &args {
            let Some(suite) = SUITES.iter().find(|s| s.0 == name) else {
                eprintln!("unknown suite: {name}");
                return ExitCode::from(2);
            };
            results.push(one(suite));
        }
    }
    let failed = results.iter().filter(|r| r["failed"] == true).count();
    let passed = results
        .iter()
        .map(|r| r["scenarios"].as_array().unwrap().len())
        .sum::<usize>();
    let sum = |k: &str| results.iter().map(|r| r[k].as_u64().unwrap()).sum::<u64>();
    println!(
        "{}",
        json!({"starts":sum("starts"),"passed":passed,"failed":failed,"contracts":sum("contracts"),"suites":results})
    );
    ExitCode::from(u8::from(failed != 0))
}
