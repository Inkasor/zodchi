use crate::pipes::Shared;
use crate::{system, End, Fault, Kind, Limits, Output, Program, Report, Talk};
use std::io;
use std::path::Path;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(15);
const DRAIN: Duration = Duration::from_secs(1);

pub(super) enum Event {
    Exited,
    Failed,
    Abort,
}

enum Done {
    Input,
    Stdout(Output),
    Stderr(Output),
    Failed,
}

struct Process {
    child: Child,
    group: system::Group,
    stopped: bool,
    reaped: bool,
    measured: crate::Measurement,
}

impl Process {
    fn stop(&mut self) -> io::Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        self.group.stop(&mut self.child)
    }

    fn reap(&mut self) -> io::Result<End> {
        let (status, measured) = system::reap(&mut self.child, &mut self.group)?;
        self.reaped = true;
        self.measured = measured;
        system::end(status)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.stop();
            let _ = self.child.wait();
        }
    }
}

struct Workers {
    shared: Arc<Shared>,
    done: Receiver<Done>,
    count: usize,
}

impl Workers {
    fn spawn(
        &mut self,
        sender: &Sender<Done>,
        work: impl FnOnce(&Shared) -> io::Result<Done> + Send + 'static,
    ) -> io::Result<()> {
        let shared = Arc::clone(&self.shared);
        let sender = sender.clone();
        // Foreign pipe holders must not extend the lifetime of the scope.
        thread::Builder::new().spawn(move || {
            let result = match work(&shared) {
                Ok(done) => done,
                Err(_) => {
                    shared.fail();
                    Done::Failed
                }
            };
            let _ = sender.send(result);
        })?;
        self.count = self.count.saturating_add(1);
        Ok(())
    }

    fn start(
        &mut self,
        child: &mut Child,
        limits: Limits,
        sender: &Sender<Done>,
    ) -> io::Result<()> {
        let missing = || io::Error::other("Missing child pipe.");
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;
        let stdin = child.stdin.take().ok_or_else(missing)?;
        self.spawn(sender, move |shared| {
            shared.read(stdout, limits.stdout, true).map(Done::Stdout)
        })?;
        self.spawn(sender, move |shared| {
            shared.read(stderr, limits.stderr, false).map(Done::Stderr)
        })?;
        self.spawn(sender, move |shared| {
            shared.write(stdin).map(|()| Done::Input)
        })
    }

    fn collect(&self, stopped: Instant) -> io::Result<(Output, Output)> {
        let mut stdout = None;
        let mut stderr = None;
        let mut failed = false;
        for _ in 0..self.count {
            let remaining = DRAIN.saturating_sub(stopped.elapsed());
            match self.done.recv_timeout(remaining) {
                Ok(Done::Stdout(output)) => stdout = Some(output),
                Ok(Done::Stderr(output)) => stderr = Some(output),
                Ok(Done::Input) => {}
                Ok(Done::Failed) => failed = true,
                Err(_) => {
                    self.shared.fail();
                    return Err(io::Error::other("Child pipes did not close."));
                }
            }
        }
        match (stdout, stderr) {
            (Some(out), Some(err)) if !failed => Ok((out, err)),
            _ => Err(io::Error::other("Child pipe service failed.")),
        }
    }
}

struct Clock<'a> {
    start: Instant,
    time: Duration,
    cancel: &'a AtomicBool,
}

impl Clock<'_> {
    fn watch(&self, events: &Receiver<Event>) -> io::Result<Option<End>> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Ok(Some(End::Cancelled));
            }
            let remaining = self.time.saturating_sub(self.start.elapsed());
            if remaining.is_zero() {
                return Ok(Some(End::TimedOut));
            }
            match events.recv_timeout(remaining.min(POLL)) {
                Ok(Event::Exited) => return Ok(None),
                Ok(Event::Abort) => return Ok(Some(End::Cancelled)),
                Ok(Event::Failed) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::other("Process supervision failed."));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

fn monitor(
    process: &mut Process,
    workers: &Workers,
    clock: Clock<'_>,
    events: Receiver<Event>,
    wake: Sender<Event>,
) -> io::Result<Report> {
    let observation = system::observer(&process.child)?;
    let (outcome, stopped, stopped_ok) = thread::scope(|scope| {
        let waiter = thread::Builder::new().spawn_scoped(scope, move || {
            let result = observation.wait();
            let event = if result.is_ok() {
                Event::Exited
            } else {
                Event::Failed
            };
            let _ = wake.send(event);
            result
        });
        let outcome = match &waiter {
            Ok(_) => clock.watch(&events),
            Err(_) => Err(io::Error::other("Could not observe child exit.")),
        };
        workers
            .shared
            .stop(outcome.as_ref().ok().copied().flatten());
        let stopped_ok = process.stop();
        let stopped = Instant::now();
        let observed = match waiter {
            Ok(handle) => handle.join().is_ok_and(|result| result.is_ok()),
            Err(_) => false,
        };
        if observed {
            (outcome, stopped, stopped_ok)
        } else {
            (
                Err(io::Error::other("Could not observe child exit.")),
                stopped,
                stopped_ok,
            )
        }
    });
    let status = process.reap();
    let outputs = workers.collect(stopped);
    stopped_ok?;
    let status = status?;
    let end = outcome?.unwrap_or(status);
    let (stdout, stderr) = outputs?;
    Ok(Report {
        end,
        stdout,
        stderr,
        elapsed: clock.start.elapsed(),
    })
}

struct SessionGuard<'a>(&'a Shared);

impl Drop for SessionGuard<'_> {
    fn drop(&mut self) {
        // A forgotten handle must not keep the scoped supervisor alive.
        self.0.abort();
    }
}

fn serve<T>(
    path: &Path,
    process: &mut Process,
    workers: &mut Workers,
    clock: Clock<'_>,
    events: Receiver<Event>,
    wake: Sender<Event>,
    body: impl FnOnce(Talk<'_>) -> T,
) -> Result<T, Fault> {
    let (send, result) = mpsc::channel();
    let shared = Arc::clone(&workers.shared);
    let shared = shared.as_ref();
    thread::scope(|scope| {
        let guard = SessionGuard(shared);
        let supervisor = thread::Builder::new()
            .spawn_scoped(scope, move || {
                let report = monitor(process, workers, clock, events, wake);
                if report.is_err() {
                    shared.fail();
                    shared.stop(None);
                    let _ = process.stop();
                    if !process.reaped {
                        let _ = process.reap();
                    }
                }
                let _ = send.send(report.map_err(|_| Fault::new(path, Kind::Io)));
            })
            .map_err(|_| Fault::new(path, Kind::Io))?;
        let value = body(Talk {
            shared,
            result: &result,
            path,
            finished: false,
        });
        drop(guard);
        supervisor.join().map_err(|_| Fault::new(path, Kind::Io))?;
        Ok(value)
    })
}

pub(super) fn launch<T>(
    program: Program<'_>,
    limits: Limits,
    start: Instant,
    cancel: &AtomicBool,
    input: Option<Vec<u8>>,
    body: impl FnOnce(Talk<'_>) -> T,
) -> Result<(T, crate::Measurement), Fault> {
    let path = program.path;
    let mut command = program.command();
    let (child, group) = system::spawn(&mut command).map_err(|kind| Fault::new(path, kind))?;
    let mut process = Process {
        child,
        group,
        stopped: false,
        reaped: false,
        measured: crate::Measurement::default(),
    };
    let (wake, events) = mpsc::channel();
    let (sender, done) = mpsc::channel();
    let mut workers = Workers {
        shared: Arc::new(Shared::new(input, limits.queue, wake.clone())),
        done,
        count: 0,
    };
    let started = workers.start(&mut process.child, limits, &sender);
    drop(sender);
    let clock = Clock {
        start,
        time: limits.time,
        cancel,
    };
    let result = match started {
        Ok(()) => serve(path, &mut process, &mut workers, clock, events, wake, body),
        Err(_) => Err(Fault::new(path, Kind::Io)),
    };
    if !process.reaped {
        workers.shared.stop(None);
        let _ = process.stop();
        let stopped = Instant::now();
        let _ = process.reap();
        let _ = workers.collect(stopped);
    }
    result.map(|value| (value, process.measured))
}
