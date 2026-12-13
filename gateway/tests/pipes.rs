#[path = "../src/process.rs"]
mod process;

use std::io::{Read, Write};
use std::process::Command;
use std::time::{Duration, Instant};

const MODE: &str = "ZODCHI_PIPES_FIXTURE";
const MIB: usize = 1024 * 1024;
const WATCHDOG: Duration = Duration::from_secs(30);

fn child(mode: &str) -> Command {
    let exe = std::env::current_exe().expect("current test executable");
    let mut cmd = Command::new(exe);
    cmd.args(["--exact", "fixture", "--nocapture"])
        .env(MODE, mode);
    cmd
}

fn emit(len: usize) {
    let chunk = vec![b'#'; 64 * 1024];
    let mut out = std::io::stdout().lock();
    let mut left = len;
    while left > 0 {
        let size = left.min(chunk.len());
        if out.write_all(&chunk[..size]).is_err() {
            return;
        }
        left -= size;
    }
    let _ = out.flush();
}

fn drain() -> usize {
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .read_to_end(&mut input)
        .expect("read stdin");
    assert!(input.iter().all(|&byte| byte == b'i'));
    input.len()
}

#[test]
fn fixture() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    std::thread::spawn(|| {
        std::thread::sleep(WATCHDOG);
        std::process::exit(9);
    });
    match mode.as_str() {
        "duplex" => {
            emit(MIB);
            let received = drain();
            emit(MIB);
            println!("<received {received}>");
        }
        "failure" => {
            drain();
            emit(16);
            std::process::exit(7);
        }
        "blocked" => loop {
            std::thread::park();
        },
        "flood" => emit(5 * MIB),
        _ => std::process::exit(8),
    }
    let _ = std::io::stdout().flush();
    std::process::exit(0);
}

fn blocked_error() -> (&'static str, Duration) {
    let input = vec![b'i'; 2 * MIB];
    let started = Instant::now();
    let result = process::exchange(child("blocked"), &input, Duration::from_millis(500));
    let elapsed = started.elapsed();
    let Err(error) = result else {
        panic!("blocked child must time out");
    };
    (error, elapsed)
}

#[test]
fn large_stdin_and_stdout_move_together() {
    let input = vec![b'i'; 2 * MIB];
    let output = process::exchange(child("duplex"), &input, Duration::from_secs(20))
        .expect("duplex exchange");
    assert_eq!(output.iter().filter(|&&byte| byte == b'#').count(), 2 * MIB);
    let marker = format!("<received {}>", input.len());
    assert!(String::from_utf8_lossy(&output).contains(&marker));
}

#[test]
fn nonzero_exit_is_an_error() {
    let result = process::exchange(child("failure"), b"iiii", Duration::from_secs(20));
    let Err(error) = result else {
        panic!("nonzero exit must fail");
    };
    assert_ne!(error, blocked_error().0);
}

#[test]
fn timeout_covers_blocked_stdin() {
    let (_, elapsed) = blocked_error();
    assert!(elapsed >= Duration::from_millis(500));
    assert!(elapsed < Duration::from_secs(10));
}

#[test]
fn output_above_limit_is_an_error() {
    let started = Instant::now();
    let result = process::exchange(child("flood"), b"", Duration::from_secs(20));
    let elapsed = started.elapsed();
    let Err(error) = result else {
        panic!("output above 4 MiB must fail");
    };
    assert!(elapsed < Duration::from_secs(20));
    assert_ne!(error, blocked_error().0);
}
