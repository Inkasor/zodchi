//! The scenarios of the Community edition, started on their own.
//! `zodchi-e2e-community [PART…]` runs the cases whose names contain a part, or all of them.

use std::{
    io::{self, Write},
    panic,
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    thread,
};
use zodchi_e2e_community::{all, child, Case};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = child(&arguments) {
        return code;
    }
    match run(&arguments) {
        Ok(code) => code,
        // The exit code still tells when stderr is gone as well.
        Err(error) => match writeln!(io::stderr(), "community scenarios: {error}") {
            Ok(()) | Err(_) => ExitCode::FAILURE,
        },
    }
}

fn run(parts: &[String]) -> io::Result<ExitCode> {
    let mut cases = all();
    let unmatched = parts
        .iter()
        .find(|part| cases.iter().all(|(name, _)| !name.contains(part.as_str())));
    if let Some(part) = unmatched {
        writeln!(io::stderr(), "no case matches {part}")?;
        return Ok(ExitCode::from(2));
    }
    cases.retain(|(name, _)| {
        parts.is_empty() || parts.iter().any(|part| name.contains(part.as_str()))
    });
    let (next, red) = (AtomicUsize::new(0), AtomicUsize::new(0));
    thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| work(&cases, &next, &red)))
            .collect();
        workers.into_iter().try_for_each(|worker| {
            worker
                .join()
                .map_err(|_payload| io::Error::other("a worker stopped"))?
        })
    })?;
    let red = red.into_inner();
    writeln!(io::stdout(), "ran {}, red {red}", cases.len())?;
    Ok(if red == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Takes cases one by one until none is left.
fn work(cases: &[Case], next: &AtomicUsize, red: &AtomicUsize) -> io::Result<()> {
    while let Some((name, case)) = cases.get(next.fetch_add(1, Relaxed)) {
        if panic::catch_unwind(*case).is_err() {
            red.fetch_add(1, Relaxed);
            writeln!(io::stdout(), "red {name}")?;
        }
    }
    Ok(())
}
