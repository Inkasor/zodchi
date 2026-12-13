use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: u64 = 4 * 1024 * 1024;
const STEP: Duration = Duration::from_millis(20);

enum Event {
    Wrote(bool),
    Read(Result<Vec<u8>, &'static str>),
}

pub fn exchange(
    mut cmd: Command,
    input: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, &'static str> {
    let deadline = Instant::now().checked_add(timeout).ok_or("io")?;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| "spawn")?;
    let result = drive(&mut child, input.to_vec(), deadline);
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

fn drive(child: &mut Child, input: Vec<u8>, deadline: Instant) -> Result<Vec<u8>, &'static str> {
    let mut stdin = child.stdin.take().ok_or("io")?;
    let stdout = child.stdout.take().ok_or("io")?;
    let (tx, rx) = mpsc::channel();

    let wtx = tx.clone();
    thread::Builder::new()
        .spawn(move || {
            let ok = stdin.write_all(&input).and_then(|_| stdin.flush()).is_ok();
            drop(stdin);
            let _ = wtx.send(Event::Wrote(ok));
        })
        .map_err(|_| "io")?;

    let rtx = tx.clone();
    thread::Builder::new()
        .spawn(move || {
            let mut buf = Vec::new();
            let r = match stdout.take(LIMIT + 1).read_to_end(&mut buf) {
                Ok(_) if buf.len() as u64 > LIMIT => Err("output_limit"),
                Ok(_) => Ok(buf),
                Err(_) => Err("io"),
            };
            let _ = rtx.send(Event::Read(r));
        })
        .map_err(|_| "io")?;

    let mut wrote: Option<bool> = None;
    let mut out: Option<Vec<u8>> = None;
    let mut status = None;
    loop {
        if status.is_none() {
            status = child.try_wait().map_err(|_| "io")?;
        }
        if let Some(st) = status {
            if !st.success() {
                return Err("provider");
            }
        }
        if let (Some(ok), Some(_), true) = (wrote, status, out.is_some()) {
            return if ok { out.ok_or("io") } else { Err("io") };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("timeout");
        }
        match rx.recv_timeout(left.min(STEP)) {
            Ok(Event::Wrote(ok)) => wrote = Some(ok),
            Ok(Event::Read(r)) => out = Some(r?),
            Err(_) => {}
        }
    }
}
