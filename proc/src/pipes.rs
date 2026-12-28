use crate::supervise::Event;
use crate::{End, Output};
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

const BLOCK: usize = 8192;

struct Capture {
    bytes: Vec<u8>,
    limit: usize,
    head: usize,
    cursor: usize,
    omitted: u64,
}

impl Capture {
    fn new(limit: usize) -> Self {
        let head = limit.div_ceil(2);
        Self {
            bytes: Vec::new(),
            limit,
            head,
            cursor: head,
            omitted: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if self.bytes.len() < self.limit {
                self.bytes.push(byte);
            } else {
                self.omitted = self.omitted.saturating_add(1);
                if let Some(slot) = self.bytes.get_mut(self.cursor) {
                    *slot = byte;
                    self.cursor = self.cursor.saturating_add(1);
                    if self.cursor == self.limit {
                        self.cursor = self.head;
                    }
                }
            }
        }
    }

    fn finish(mut self) -> Output {
        // Only the suffix is circular; the prefix never moves.
        if let Some(tail) = self.bytes.get_mut(self.head..) {
            tail.rotate_left(self.cursor.saturating_sub(self.head));
        }
        Output {
            bytes: self.bytes,
            omitted: self.omitted,
        }
    }
}

#[derive(Default)]
struct State {
    queue: VecDeque<u8>,
    partial: Vec<u8>,
    tick: Option<Duration>,
    lost: bool,
    eof: bool,
    failed: bool,
    stopped: Option<ErrorKind>,
    pending: Option<Vec<u8>>,
    written: Option<io::Result<()>>,
    closing: bool,
    refused: bool,
    writing: bool,
    settling: bool,
}

impl State {
    fn quiet(&self) -> bool {
        let over = self.lost || self.eof || self.failed || self.stopped.is_some();
        self.queue.is_empty() && !over
    }

    fn check(&self) -> io::Result<()> {
        match self.stopped {
            Some(kind @ (ErrorKind::TimedOut | ErrorKind::Interrupted)) => Err(kind.into()),
            _ if self.failed => Err(io::Error::other("Process communication failed.")),
            _ => Ok(()),
        }
    }
}

pub(super) struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    events: Sender<Event>,
    dialog: bool,
    queue: usize,
}

impl Shared {
    pub(super) fn new(input: Option<Vec<u8>>, queue: usize, events: Sender<Event>) -> Self {
        let dialog = input.is_none();
        Self {
            state: Mutex::new(State {
                pending: input,
                closing: !dialog,
                ..State::default()
            }),
            changed: Condvar::new(),
            events,
            dialog,
            queue,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn wait<'a>(&self, guard: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed
            .wait(guard)
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(super) fn tick(&self, every: Duration) {
        self.lock().tick = Some(every);
    }

    /// Waits for news of the child; `WouldBlock` after a tick keeps the part already read.
    fn pause<'a>(
        &self,
        mut guard: MutexGuard<'a, State>,
        part: &mut Vec<u8>,
    ) -> io::Result<MutexGuard<'a, State>> {
        let Some(every) = guard.tick else {
            return Ok(self.wait(guard));
        };
        let (next, late) = self
            .changed
            .wait_timeout(guard, every)
            .unwrap_or_else(|error| error.into_inner());
        guard = next;
        if late.timed_out() && guard.quiet() {
            guard.partial = std::mem::take(part);
            return Err(ErrorKind::WouldBlock.into());
        }
        Ok(guard)
    }

    pub(super) fn abort(&self) {
        let _ = self.events.send(Event::Abort);
    }

    pub(super) fn fail(&self) {
        self.lock().failed = true;
        self.changed.notify_all();
        let _ = self.events.send(Event::Failed);
    }

    pub(super) fn stop(&self, end: Option<End>) {
        let mut state = self.lock();
        state.stopped = Some(match end {
            Some(End::TimedOut) => ErrorKind::TimedOut,
            Some(End::Cancelled) => ErrorKind::Interrupted,
            _ => ErrorKind::BrokenPipe,
        });
        state.pending = None;
        self.changed.notify_all();
    }

    pub(super) fn close(&self) {
        self.lock().closing = true;
        self.changed.notify_all();
    }

    pub(super) fn send(&self, mut bytes: &[u8]) -> io::Result<()> {
        loop {
            let mut state = self.lock();
            state.check()?;
            if let Some(kind) = state.stopped {
                return Err(kind.into());
            }
            if state.refused {
                return Err(ErrorKind::BrokenPipe.into());
            }
            let count = bytes.len().min(BLOCK);
            let (part, rest) = bytes.split_at(count);
            state.pending = Some(part.to_vec());
            self.changed.notify_all();
            loop {
                if state.settling && state.failed {
                    return Err(ErrorKind::BrokenPipe.into());
                }
                if let Some(result) = state.written.take() {
                    state.check()?;
                    result?;
                    break;
                }
                state.check()?;
                if let Some(kind) = state.stopped {
                    if !state.writing {
                        return Err(kind.into());
                    }
                    // The child may have read this block before it ended, so the writer decides.
                    // A stalled write ends when `Workers::collect` calls `fail` after `DRAIN`.
                    if !state.settling {
                        state.settling = true;
                        self.changed.notify_all();
                    }
                }
                state = self.wait(state);
            }
            if rest.is_empty() {
                return Ok(());
            }
            bytes = rest;
        }
    }

    pub(super) fn line(&self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        let mut state = self.lock();
        let mut line = std::mem::take(&mut state.partial);
        loop {
            state.check()?;
            while let Some(byte) = state.queue.pop_front() {
                if line.len() == limit {
                    drop(state);
                    self.abort();
                    return Err(ErrorKind::InvalidData.into());
                }
                line.push(byte);
                if byte == b'\n' {
                    return Ok(Some(line));
                }
            }
            if state.lost {
                drop(state);
                self.abort();
                return Err(ErrorKind::InvalidData.into());
            }
            if state.eof {
                return Ok((!line.is_empty()).then_some(line));
            }
            state = self.pause(state, &mut line)?;
        }
    }

    /// Exactly `count` bytes; the caller bounds the count.
    pub(super) fn exact(&self, count: usize) -> io::Result<Vec<u8>> {
        let mut state = self.lock();
        let mut bytes = std::mem::take(&mut state.partial);
        loop {
            state.check()?;
            let ready = count.saturating_sub(bytes.len()).min(state.queue.len());
            bytes.extend(state.queue.drain(..ready));
            if bytes.len() == count {
                return Ok(bytes);
            }
            if state.lost || state.eof {
                let kind = if state.lost {
                    ErrorKind::InvalidData
                } else {
                    ErrorKind::UnexpectedEof
                };
                drop(state);
                self.abort();
                return Err(kind.into());
            }
            state = self.pause(state, &mut bytes)?;
        }
    }

    fn enqueue(&self, bytes: &[u8]) {
        let mut state = self.lock();
        if !state.lost {
            let available = self.queue.saturating_sub(state.queue.len());
            state.queue.extend(bytes.iter().take(available).copied());
            // Never join bytes from opposite sides of a gap.
            state.lost = bytes.len() > available;
            self.changed.notify_all();
        }
    }

    pub(super) fn read(
        &self,
        mut pipe: impl Read,
        limit: usize,
        stdout: bool,
    ) -> io::Result<Output> {
        let mut capture = Capture::new(limit);
        let mut buffer = [0_u8; BLOCK];
        loop {
            let count = match pipe.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            let bytes = buffer
                .get(..count)
                .ok_or_else(|| io::Error::other("Invalid pipe read count."))?;
            capture.push(bytes);
            if stdout && self.dialog {
                self.enqueue(bytes);
            }
        }
        if stdout && self.dialog {
            self.lock().eof = true;
            self.changed.notify_all();
        }
        Ok(capture.finish())
    }

    fn next_write(&self) -> Option<Vec<u8>> {
        let mut state = self.lock();
        loop {
            if let Some(bytes) = state.pending.take() {
                state.writing = true;
                return Some(bytes);
            }
            if state.closing || state.stopped.is_some() {
                return None;
            }
            state = self.wait(state);
        }
    }

    pub(super) fn write(&self, mut pipe: impl Write) -> io::Result<()> {
        while let Some(bytes) = self.next_write() {
            let result = pipe.write_all(&bytes).and_then(|()| pipe.flush());
            if !self.dialog {
                return match result {
                    Err(error) if crate::system::closed_pipe(&error) => Ok(()),
                    other => other,
                };
            }
            // A child that stopped reading still has an exit code and a reason to tell.
            let closed = result.as_ref().is_err_and(crate::system::closed_pipe);
            let failed = result.is_err();
            let mut state = self.lock();
            state.writing = false;
            state.refused = closed;
            state.written = Some(result);
            drop(state);
            self.changed.notify_all();
            if closed {
                return Ok(());
            }
            if failed {
                return Err(io::Error::other("Could not write to the child."));
            }
        }
        Ok(())
    }
}

/// Only keeps a regression from hanging; the condition variable decides the schedule.
const SAFETY: Duration = Duration::from_secs(5);

/// A child that ends after it consumed a block and before the writer reports it.
struct Gate<'a> {
    shared: &'a Shared,
    end: Option<End>,
    late: crate::LateWrite,
    done: &'a AtomicBool,
    taken: &'a mut Vec<u8>,
    early: &'a mut bool,
}

impl Gate<'_> {
    fn returned(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    fn wait(&self, ready: impl Fn(&State) -> bool) {
        let guard = self.shared.lock();
        drop(
            self.shared
                .changed
                .wait_timeout_while(guard, SAFETY, |state| !ready(state))
                .unwrap_or_else(|error| error.into_inner()),
        );
    }
}

impl Write for Gate<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.taken.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.shared.stop(self.end);
        self.wait(|state| state.settling || self.returned());
        if self.late == crate::LateWrite::Stalled {
            self.shared.fail();
            self.wait(|_| self.returned());
        }
        *self.early = self.returned();
        match self.late {
            crate::LateWrite::Closed => Err(ErrorKind::BrokenPipe.into()),
            crate::LateWrite::Sent | crate::LateWrite::Stalled => Ok(()),
        }
    }
}

pub(super) fn rehearse(bytes: &[u8], end: Option<End>, late: crate::LateWrite) -> crate::LateSend {
    let (sender, _events) = std::sync::mpsc::channel();
    let shared = Shared::new(None, 0, sender);
    let done = AtomicBool::new(false);
    let mut taken = Vec::new();
    let mut early = false;
    let gate = Gate {
        shared: &shared,
        end,
        late,
        done: &done,
        taken: &mut taken,
        early: &mut early,
    };
    let result = std::thread::scope(|scope| {
        let writer = &shared;
        scope.spawn(move || writer.write(gate));
        let result = shared.send(bytes);
        let guard = shared.lock();
        done.store(true, Ordering::Release);
        drop(guard);
        shared.changed.notify_all();
        shared.close();
        result
    });
    crate::LateSend {
        result,
        taken,
        early,
    }
}
