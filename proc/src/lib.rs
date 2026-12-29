mod pipes;
mod supervise;

#[cfg(unix)]
#[allow(unsafe_code)]
mod unix;
#[cfg(unix)]
use unix as system;

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(windows)]
use windows as system;

use pipes::Shared;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

pub struct Program<'a> {
    pub path: &'a Path,
    pub args: &'a [&'a OsStr],
    pub cwd: &'a Path,
    pub remove: &'a [&'a OsStr],
    pub set: &'a [(&'a OsStr, &'a OsStr)],
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub time: Duration,
    pub stdout: usize,
    pub stderr: usize,
    /// Bytes of a dialogue kept until the body reads them; more of them end the dialogue.
    pub queue: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Code(i32),
    Signal(i32),
    TimedOut,
    Cancelled,
}

/// How the write of a block ends once the child has already exited.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LateWrite {
    Sent,
    Closed,
    Stalled,
}

/// What a send at the exit of the child gave; `early` means it returned before the writer.
#[doc(hidden)]
#[derive(Debug)]
pub struct LateSend {
    pub result: io::Result<()>,
    pub taken: Vec<u8>,
    pub early: bool,
}

/// Rehearses a send whose child ends before the writer reports the block; starts no program.
#[doc(hidden)]
pub fn send_at_exit(bytes: &[u8], end: Option<End>, late: LateWrite) -> LateSend {
    pipes::rehearse(bytes, end, late)
}

#[derive(Debug)]
pub struct Output {
    pub bytes: Vec<u8>,
    pub omitted: u64,
}

#[derive(Debug)]
pub struct Report {
    pub end: End,
    pub stdout: Output,
    pub stderr: Output,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Invalid,
    Missing,
    Denied,
    Capacity,
    Start,
    Io,
}

#[derive(Debug)]
pub struct Fault {
    kind: Kind,
    place: PathBuf,
    reason: &'static str,
    next: &'static str,
}

impl Fault {
    pub fn new(path: &Path, kind: Kind) -> Self {
        let (reason, next) = match kind {
            Kind::Invalid => (
                "The program or its launch settings are invalid.",
                "Check the absolute executable path, time limit and argument and environment fields.",
            ),
            Kind::Missing => (
                "The executable or working directory was not found.",
                "Check that the executable and working directory exist.",
            ),
            Kind::Denied => (
                "Permission to start the program was denied.",
                "Check execute permission and access to the working directory.",
            ),
            Kind::Capacity => (
                "All process group slots are in use.",
                "Wait for a running program to finish before starting another.",
            ),
            Kind::Start => (
                "The program could not be started under process tree supervision.",
                "Check the executable format and system process and job limits.",
            ),
            Kind::Io => (
                "Process supervision or pipe communication did not complete.",
                "Check cancellation, process permissions and open pipe handles.",
            ),
        };
        Self {
            kind,
            place: path.to_owned(),
            reason,
            next,
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn place(&self) -> &Path {
        &self.place
    }

    pub fn reason(&self) -> &str {
        self.reason
    }

    pub fn next(&self) -> &str {
        self.next
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {} {}", self.place.display(), self.reason, self.next)
    }
}

impl Error for Fault {}

fn clean(value: &OsStr) -> bool {
    !value.as_encoded_bytes().contains(&0)
}

fn key(value: &OsStr) -> bool {
    !value.is_empty() && clean(value) && !value.as_encoded_bytes().contains(&b'=')
}

/// Windows keeps the folder of each drive in hidden variables such as `=C:`.
/// PowerShell and cmd hand them on, and a caller that removes every name meets them.
fn removable(value: &OsStr) -> bool {
    match value.as_encoded_bytes().split_first() {
        Some((b'=', rest)) => !rest.is_empty() && !rest.contains(&0) && !rest.contains(&b'='),
        _ => key(value),
    }
}

impl Program<'_> {
    fn validate(&self, limits: Limits) -> Result<(), Fault> {
        if self.path.is_absolute()
            && !limits.time.is_zero()
            && clean(self.path.as_os_str())
            && clean(self.cwd.as_os_str())
            && self.args.iter().all(|arg| clean(arg))
            && self.remove.iter().all(|name| removable(name))
            && self
                .set
                .iter()
                .all(|(name, value)| key(name) && clean(value))
        {
            Ok(())
        } else {
            Err(Fault::new(self.path, Kind::Invalid))
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.path);
        command
            .args(self.args)
            .current_dir(self.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in self.remove {
            command.env_remove(name);
        }
        for (name, value) in self.set {
            command.env(name, value);
        }
        command
    }
}

fn start_error(error: io::Error) -> Kind {
    match error.kind() {
        io::ErrorKind::NotFound => Kind::Missing,
        io::ErrorKind::PermissionDenied => Kind::Denied,
        io::ErrorKind::InvalidInput => Kind::Invalid,
        _ => Kind::Start,
    }
}

/// What a measurement covers. Never Zodchi itself and never the whole system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The whole tree in the Windows Job object, including processes that already ended.
    Job,
    /// Only the started process plus those descendants it waited for itself;
    /// other descendants are not counted.
    Leader,
}

/// What a memory figure means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    /// `PeakJobMemoryUsed`: peak committed private memory of the job.
    PeakCommit,
    /// `ru_maxrss`: peak resident set size.
    PeakResident,
}

/// Peak memory of the measured run only, never of Zodchi or of the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub kind: MemoryKind,
    pub scope: Scope,
    pub bytes: u64,
}

/// Bytes written by the measured run only, never by Zodchi or by the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    pub measure: WriteMeasure,
    pub scope: Scope,
    pub bytes: u64,
}

/// Measurements of one run; None means the value is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Measurement {
    pub memory: Option<Memory>,
    pub written: Option<Written>,
}

/// Converts `ru_maxrss` to bytes: None when negative, `kib` multiplies by 1024 with a check.
#[doc(hidden)]
pub fn maxrss_bytes(value: i64, kib: bool) -> Option<u64> {
    let value = u64::try_from(value).ok()?;
    if kib {
        value.checked_mul(1024)
    } else {
        Some(value)
    }
}

pub fn run(
    program: Program<'_>,
    limits: Limits,
    input: Vec<u8>,
    cancel: &AtomicBool,
) -> Result<Report, Fault> {
    run_measured(program, limits, input, cancel).map(|(report, _)| report)
}

/// Like `run`, with the measurement of the run alone (never Zodchi or the system).
pub fn run_measured(
    program: Program<'_>,
    limits: Limits,
    input: Vec<u8>,
    cancel: &AtomicBool,
) -> Result<(Report, Measurement), Fault> {
    program.validate(limits)?;
    let start = Instant::now();
    if cancel.load(Ordering::Acquire) {
        let empty = || Output {
            bytes: Vec::new(),
            omitted: 0,
        };
        return Ok((
            Report {
                end: End::Cancelled,
                stdout: empty(),
                stderr: empty(),
                elapsed: start.elapsed(),
            },
            Measurement::default(),
        ));
    }
    let (report, measured) =
        supervise::launch(program, limits, start, cancel, Some(input), |session| {
            session.finish()
        })?;
    Ok((report?, measured))
}

pub fn talk<T>(
    program: Program<'_>,
    limits: Limits,
    cancel: &AtomicBool,
    body: impl FnOnce(Talk<'_>) -> T,
) -> Result<T, Fault> {
    program.validate(limits)?;
    let start = Instant::now();
    if cancel.load(Ordering::Acquire) {
        return Err(Fault::new(program.path, Kind::Io));
    }
    supervise::launch(program, limits, start, cancel, None, body).map(|(value, _)| value)
}

pub struct Talk<'a> {
    shared: &'a Shared,
    result: &'a Receiver<Result<Report, Fault>>,
    path: &'a Path,
    finished: bool,
}

impl Talk<'_> {
    /// From now on `line` and `exact` wait no longer than `every` and then return
    /// `WouldBlock`. What has come is kept: look at the clock and the cancel, then repeat the call.
    pub fn tick(&mut self, every: Duration) {
        self.shared.tick(every);
    }

    pub fn send(&mut self, line: &[u8]) -> io::Result<()> {
        self.shared.send(line)
    }

    pub fn line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        self.shared.line(limit)
    }

    /// Exactly `count` bytes, for protocols that announce the length.
    pub fn exact(&mut self, count: usize) -> io::Result<Vec<u8>> {
        self.shared.exact(count)
    }

    pub fn finish(mut self) -> Result<Report, Fault> {
        self.shared.close();
        self.finished = true;
        self.result
            .recv()
            .map_err(|_| Fault::new(self.path, Kind::Io))?
    }
}

impl Drop for Talk<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.shared.abort();
            let _ = self.result.recv();
        }
    }
}

pub fn install_handlers() -> Result<(), Fault> {
    system::install_handlers()
}

/// Conservative available physical memory in bytes; None when the system cannot tell.
pub fn available_memory() -> Option<u64> {
    system::available_memory()
}

/// The text in the ANSI or OEM code page of Windows, whichever gives the more plausible letters.
/// None on other systems and when the system cannot decode it.
pub fn local_text(bytes: &[u8]) -> Option<String> {
    system::local_text(bytes)
}

/// `local_text` with these code pages instead of those of the system.
#[cfg(windows)]
#[doc(hidden)]
pub fn text_in(bytes: &[u8], pages: [u32; 2]) -> Option<String> {
    system::text_in(bytes, pages)
}

/// The system-wide memory pressure level reported by macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryPressure {
    Normal,
    Warning,
    Critical,
}

/// Interprets one reading of the macOS pressure level: call status, returned size and value.
/// None means unknown (a failed call, a wrong size or an unrecognized value), never Normal.
#[doc(hidden)]
pub fn memory_pressure_reading(status: i32, size: usize, raw: i32) -> Option<MemoryPressure> {
    if status != 0 || size != std::mem::size_of::<i32>() {
        return None;
    }
    match raw {
        1 => Some(MemoryPressure::Normal),
        2 => Some(MemoryPressure::Warning),
        4 => Some(MemoryPressure::Critical),
        _ => None,
    }
}

/// System-wide memory pressure on macOS. None means unknown, never Normal;
/// every other system gives None.
pub fn memory_pressure() -> Option<MemoryPressure> {
    #[cfg(target_os = "macos")]
    {
        system::memory_pressure()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// What a write counter counts. Counters of different measures are never comparable.
///
/// Both measures cover the current process only: child processes are not
/// included and there are no system-wide totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMeasure {
    /// Bytes the process itself passed to write calls (files, pipes, sockets,
    /// console), regardless of any cache. Source: `IO_COUNTERS.WriteTransferCount`
    /// on Windows, `wchar` of `/proc/self/io` on Linux.
    Logical,
    /// Bytes the process sent to a storage device. Source: `write_bytes` of
    /// `/proc/self/io` on Linux, `ri_diskio_byteswritten` on macOS. It may lag
    /// behind write calls because the cache is flushed later.
    Storage,
}

/// One reading of a write counter of the current process only (children are not
/// included, no system-wide totals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteSample {
    pub measure: WriteMeasure,
    pub bytes: u64,
}

impl WriteSample {
    /// Bytes written since `earlier`; None for different measures or when the
    /// counter decreased (a reset).
    pub fn since(&self, earlier: &WriteSample) -> Option<u64> {
        if self.measure != earlier.measure {
            return None;
        }
        self.bytes.checked_sub(earlier.bytes)
    }
}

/// Reads the write counter of the current process only; children are not
/// included and there are no system-wide totals. None when the system does not
/// support the measure or the call fails.
pub fn written(measure: WriteMeasure) -> Option<WriteSample> {
    system::written(measure).map(|bytes| WriteSample { measure, bytes })
}

/// Reads `wchar` (Logical) or `write_bytes` (Storage) of `/proc/self/io` text; any deviation gives None.
#[doc(hidden)]
pub fn proc_io_written(text: &str, measure: WriteMeasure) -> Option<u64> {
    let want = match measure {
        WriteMeasure::Logical => "wchar",
        WriteMeasure::Storage => "write_bytes",
    };
    let mut found = None;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key == want {
                if found.is_some() {
                    return None;
                }
                let mut parts = value.split_ascii_whitespace();
                let digits = parts.next()?;
                if parts.next().is_some() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                found = Some(digits.parse::<u64>().ok()?);
            }
        }
    }
    found
}

/// Reads `MemAvailable` of `/proc/meminfo` text as bytes; any deviation gives None.
#[doc(hidden)]
pub fn meminfo_available(text: &str) -> Option<u64> {
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':') {
            if key == "MemAvailable" {
                let mut parts = value.split_ascii_whitespace();
                let digits = parts.next()?;
                let unit = parts.next()?;
                if parts.next().is_some()
                    || unit != "kB"
                    || digits.is_empty()
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return None;
                }
                return digits.parse::<u64>().ok()?.checked_mul(1024);
            }
        }
    }
    None
}

/// Converts a page count to bytes; None on a zero page size or overflow.
#[doc(hidden)]
pub fn pages_bytes(pages: u64, page_size: u64) -> Option<u64> {
    if page_size == 0 {
        return None;
    }
    pages.checked_mul(page_size)
}

/// What the caller knows about a cgroup subtree; the decoder cannot infer it from the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupOwnership {
    Dedicated,
    Shared,
}

/// Raw cgroup v2 texts of one job subtree root, taken after the job completed:
/// `cgroup.events`, `memory.peak` and `io.stat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CgroupSample<'a> {
    pub ownership: CgroupOwnership,
    pub events: &'a str,
    pub memory_peak: &'a str,
    pub io_stat: &'a str,
}

/// Figures of the whole subtree, never convertible to the leader measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CgroupMeasurement {
    /// Peak charged cgroup memory, not resident set size.
    pub memory_peak_bytes: u64,
    /// Storage writes (`wbytes`) of all devices; may lag behind cached writes.
    pub storage_written_bytes: u64,
}

/// Why a cgroup sample is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupFault {
    Shared,
    Populated,
    Partial,
    Duplicate,
    Ambiguous,
    Overflow,
}

fn cgroup_number(text: &str) -> Result<u64, CgroupFault> {
    if text.is_empty() {
        return Err(CgroupFault::Partial);
    }
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CgroupFault::Ambiguous);
    }
    text.parse().map_err(|_| CgroupFault::Overflow)
}

fn cgroup_device(text: &str) -> Result<u32, CgroupFault> {
    let number = cgroup_number(text).map_err(|_| CgroupFault::Ambiguous)?;
    u32::try_from(number).map_err(|_| CgroupFault::Ambiguous)
}

fn cgroup_lines(text: &str) -> Result<Vec<&str>, CgroupFault> {
    let body = text.strip_suffix('\n').ok_or(CgroupFault::Partial)?;
    let lines: Vec<&str> = body.split('\n').collect();
    if lines.iter().any(|line| line.is_empty()) {
        return Err(CgroupFault::Ambiguous);
    }
    Ok(lines)
}

fn cgroup_fields<'a>(
    pairs: impl Iterator<Item = &'a str>,
    separator: char,
) -> Result<std::collections::BTreeMap<&'a str, &'a str>, CgroupFault> {
    let mut fields = std::collections::BTreeMap::new();
    for pair in pairs {
        let (key, value) = pair.split_once(separator).ok_or(CgroupFault::Ambiguous)?;
        if key.is_empty() || value.contains(' ') {
            return Err(CgroupFault::Ambiguous);
        }
        if fields.insert(key, value).is_some() {
            return Err(CgroupFault::Duplicate);
        }
        if value.is_empty() {
            return Err(CgroupFault::Partial);
        }
    }
    Ok(fields)
}

fn cgroup_vacant(text: &str) -> Result<(), CgroupFault> {
    let fields = cgroup_fields(cgroup_lines(text)?.into_iter(), ' ')?;
    match (fields.get("populated"), fields.get("frozen")) {
        (None, _) | (_, None) => Err(CgroupFault::Partial),
        (Some(&"0"), Some(&("0" | "1"))) => Ok(()),
        (Some(&"1"), Some(&("0" | "1"))) => Err(CgroupFault::Populated),
        _ => Err(CgroupFault::Ambiguous),
    }
}

fn cgroup_storage(text: &str) -> Result<u64, CgroupFault> {
    let mut devices = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for line in cgroup_lines(text)? {
        let mut tokens = line.split(' ');
        let device = tokens.next().unwrap_or_default();
        let (major, minor) = device.split_once(':').ok_or(CgroupFault::Ambiguous)?;
        if !devices.insert((cgroup_device(major)?, cgroup_device(minor)?)) {
            return Err(CgroupFault::Duplicate);
        }
        let fields = cgroup_fields(tokens, '=')?;
        let field = |key: &str| match fields.get(key) {
            Some(value) => cgroup_number(value),
            None => Err(CgroupFault::Partial),
        };
        for key in ["rbytes", "rios", "wios", "dbytes", "dios"] {
            field(key)?;
        }
        let written = field("wbytes")?;
        total = total.checked_add(written).ok_or(CgroupFault::Overflow)?;
    }
    Ok(total)
}

/// Decodes a sample of a dedicated, completed and empty subtree; anything else is a fault.
pub fn decode_cgroup(sample: CgroupSample<'_>) -> Result<CgroupMeasurement, CgroupFault> {
    if sample.ownership == CgroupOwnership::Shared {
        return Err(CgroupFault::Shared);
    }
    cgroup_vacant(sample.events)?;
    let [peak] = cgroup_lines(sample.memory_peak)?[..] else {
        return Err(CgroupFault::Ambiguous);
    };
    Ok(CgroupMeasurement {
        memory_peak_bytes: cgroup_number(peak)?,
        storage_written_bytes: cgroup_storage(sample.io_stat)?,
    })
}

/// What the caller recorded for the job directory while it owned it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CgroupIdentity {
    pub device: u64,
    pub inode: u64,
}

/// One job cgroup. The caller proves that it is dedicated and completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CgroupJob<'a> {
    pub ownership: CgroupOwnership,
    pub path: &'a Path,
    pub identity: CgroupIdentity,
}

/// Why a job cgroup was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupReadFault {
    Unsupported,
    Invalid,
    Missing,
    Denied,
    NotCgroup,
    Substituted,
    Oversized,
    Malformed,
    Io,
    Sample(CgroupFault),
}

/// Access to one job directory; `read` may return more than `limit` to show an excess.
#[doc(hidden)]
pub trait CgroupSource {
    fn identity(&mut self) -> Result<CgroupIdentity, CgroupReadFault>;
    fn read(&mut self, name: &'static str, limit: usize) -> Result<Vec<u8>, CgroupReadFault>;
}

fn cgroup_text(bytes: Vec<u8>, limit: usize) -> Result<String, CgroupReadFault> {
    if bytes.len() > limit {
        return Err(CgroupReadFault::Oversized);
    }
    String::from_utf8(bytes).map_err(|_| CgroupReadFault::Malformed)
}

fn cgroup_same(
    expected: CgroupIdentity,
    source: &mut dyn CgroupSource,
) -> Result<(), CgroupReadFault> {
    if source.identity()? == expected {
        Ok(())
    } else {
        Err(CgroupReadFault::Substituted)
    }
}

fn cgroup_empty_events(source: &mut dyn CgroupSource) -> Result<String, CgroupReadFault> {
    let events = cgroup_text(source.read("cgroup.events", 4096)?, 4096)?;
    cgroup_vacant(&events).map_err(CgroupReadFault::Sample)?;
    Ok(events)
}

/// Reads one sample between two checks of the identity and of the empty subtree.
#[doc(hidden)]
pub fn read_cgroup_from(
    ownership: CgroupOwnership,
    expected: CgroupIdentity,
    source: &mut dyn CgroupSource,
) -> Result<CgroupMeasurement, CgroupReadFault> {
    if ownership == CgroupOwnership::Shared {
        return Err(CgroupReadFault::Sample(CgroupFault::Shared));
    }
    cgroup_same(expected, source)?;
    cgroup_empty_events(source)?;
    let memory_peak = cgroup_text(source.read("memory.peak", 64)?, 64)?;
    let io_stat = cgroup_text(source.read("io.stat", 65536)?, 65536)?;
    let events = cgroup_empty_events(source)?;
    cgroup_same(expected, source)?;
    decode_cgroup(CgroupSample {
        ownership,
        events: &events,
        memory_peak: &memory_peak,
        io_stat: &io_stat,
    })
    .map_err(CgroupReadFault::Sample)
}

/// Reads the memory peak alone between the same checks; `io.stat` is never requested.
#[doc(hidden)]
pub fn read_cgroup_peak_from(
    ownership: CgroupOwnership,
    expected: CgroupIdentity,
    source: &mut dyn CgroupSource,
) -> Result<u64, CgroupReadFault> {
    if ownership == CgroupOwnership::Shared {
        return Err(CgroupReadFault::Sample(CgroupFault::Shared));
    }
    cgroup_same(expected, source)?;
    cgroup_empty_events(source)?;
    let peak = cgroup_text(source.read("memory.peak", 64)?, 64)?;
    cgroup_empty_events(source)?;
    cgroup_same(expected, source)?;
    let lines = cgroup_lines(&peak).map_err(CgroupReadFault::Sample)?;
    let [line] = lines[..] else {
        return Err(CgroupReadFault::Sample(CgroupFault::Ambiguous));
    };
    match cgroup_number(line).map_err(CgroupReadFault::Sample)? {
        0 => Err(CgroupReadFault::Sample(CgroupFault::Ambiguous)),
        bytes => Ok(bytes),
    }
}

/// Whether `/proc/self/mountinfo` text shows the device as cgroup v2 and as nothing else.
#[doc(hidden)]
pub fn mountinfo_cgroup2(text: &str, major: u64, minor: u64) -> bool {
    let device = format!("{major}:{minor}");
    let mut found = false;
    for line in text.lines() {
        let (head, tail) = line.split_once(" - ").unwrap_or((line, ""));
        if head.split(' ').nth(2) != Some(device.as_str()) {
            continue;
        }
        // Six fields always stand before the separator.
        if head.split(' ').count() < 6 || tail.split(' ').next() != Some("cgroup2") {
            return false;
        }
        found = true;
    }
    found
}

/// Reads the figures of one completed job from its own cgroup v2 directory, read-only.
///
/// They cover the whole job subtree and are never merged with the leader-only
/// `Measurement`. The caller proves that the job is dedicated and completed and
/// supplies the identity it recorded; no cgroup is ever searched for here.
/// Every system but Linux gives `Unsupported`.
pub fn read_cgroup(job: CgroupJob<'_>) -> Result<CgroupMeasurement, CgroupReadFault> {
    if job.ownership == CgroupOwnership::Shared {
        return Err(CgroupReadFault::Sample(CgroupFault::Shared));
    }
    if !job.path.is_absolute() {
        return Err(CgroupReadFault::Invalid);
    }
    #[cfg(target_os = "linux")]
    {
        read_cgroup_directory(job)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(CgroupReadFault::Unsupported)
    }
}

/// Reads only the peak charged memory, in bytes, of one completed job, read-only.
///
/// For a job whose io controller is unavailable: `io.stat` is never read. The
/// caller's duties and all checks are those of `read_cgroup`; a zero peak is refused.
/// Every system but Linux gives `Unsupported`.
pub fn read_cgroup_peak(job: CgroupJob<'_>) -> Result<u64, CgroupReadFault> {
    if job.ownership == CgroupOwnership::Shared {
        return Err(CgroupReadFault::Sample(CgroupFault::Shared));
    }
    if !job.path.is_absolute() {
        return Err(CgroupReadFault::Invalid);
    }
    #[cfg(target_os = "linux")]
    {
        let mut source = open_cgroup_directory(job)?;
        read_cgroup_peak_from(job.ownership, job.identity, &mut source)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(CgroupReadFault::Unsupported)
    }
}

#[cfg(target_os = "linux")]
fn cgroup_io_fault(error: io::Error) -> CgroupReadFault {
    match error.kind() {
        io::ErrorKind::NotFound => CgroupReadFault::Missing,
        io::ErrorKind::PermissionDenied => CgroupReadFault::Denied,
        _ => CgroupReadFault::Io,
    }
}

/// At most `limit` plus one byte, so that an excess is seen but never loaded.
#[cfg(target_os = "linux")]
fn cgroup_bytes(file: std::fs::File, limit: usize) -> Result<Vec<u8>, CgroupReadFault> {
    use std::io::Read;
    let bound = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let mut bytes = Vec::new();
    file.take(bound)
        .read_to_end(&mut bytes)
        .map_err(cgroup_io_fault)?;
    Ok(bytes)
}

#[cfg(target_os = "linux")]
struct CgroupDirectory<'a> {
    path: &'a Path,
    handle: std::fs::File,
}

#[cfg(target_os = "linux")]
impl CgroupSource for CgroupDirectory<'_> {
    fn identity(&mut self) -> Result<CgroupIdentity, CgroupReadFault> {
        use std::os::unix::fs::MetadataExt;
        let held = self.handle.metadata().map_err(cgroup_io_fault)?;
        let named = std::fs::symlink_metadata(self.path).map_err(cgroup_io_fault)?;
        if (held.dev(), held.ino()) != (named.dev(), named.ino()) {
            return Err(CgroupReadFault::Substituted);
        }
        Ok(CgroupIdentity {
            device: held.dev(),
            inode: held.ino(),
        })
    }

    fn read(&mut self, name: &'static str, limit: usize) -> Result<Vec<u8>, CgroupReadFault> {
        use std::os::unix::{fs::MetadataExt, io::AsRawFd};
        let device = self.handle.metadata().map_err(cgroup_io_fault)?.dev();
        // Through the held handle a replaced path cannot redirect the read.
        let path = format!("/proc/self/fd/{}/{name}", self.handle.as_raw_fd());
        let named = std::fs::symlink_metadata(&path).map_err(cgroup_io_fault)?;
        if !named.is_file() {
            return Err(CgroupReadFault::Substituted);
        }
        let file = std::fs::File::open(&path).map_err(cgroup_io_fault)?;
        let opened = file.metadata().map_err(cgroup_io_fault)?;
        if !opened.is_file() || opened.dev() != device {
            return Err(CgroupReadFault::Substituted);
        }
        cgroup_bytes(file, limit)
    }
}

/// Pins the job directory after the identity and mount checks.
#[cfg(target_os = "linux")]
fn open_cgroup_directory(job: CgroupJob<'_>) -> Result<CgroupDirectory<'_>, CgroupReadFault> {
    const MOUNTS: usize = 1024 * 1024;
    let named = std::fs::symlink_metadata(job.path).map_err(cgroup_io_fault)?;
    if !named.is_dir() {
        return Err(CgroupReadFault::Substituted);
    }
    let handle = std::fs::File::open(job.path).map_err(cgroup_io_fault)?;
    let path = job.path;
    let mut source = CgroupDirectory { path, handle };
    cgroup_same(job.identity, &mut source)?;
    let mounts = std::fs::File::open("/proc/self/mountinfo").map_err(cgroup_io_fault)?;
    let mounts = cgroup_text(cgroup_bytes(mounts, MOUNTS)?, MOUNTS)?;
    let device = job.identity.device;
    let major = ((device >> 8) & 0xfff) | ((device >> 32) & !0xfff);
    let minor = (device & 0xff) | ((device >> 12) & !0xff);
    if !mountinfo_cgroup2(&mounts, major, minor) {
        return Err(CgroupReadFault::NotCgroup);
    }
    Ok(source)
}

#[cfg(target_os = "linux")]
fn read_cgroup_directory(job: CgroupJob<'_>) -> Result<CgroupMeasurement, CgroupReadFault> {
    let mut source = open_cgroup_directory(job)?;
    read_cgroup_from(job.ownership, job.identity, &mut source)
}

/// Why a step of the job cgroup lifecycle was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupLifecycleFault {
    /// The name is not one strict component.
    Name,
    /// The parent already has a child of this name.
    Exists,
    Read(CgroupReadFault),
}

/// Checks that a directory is the recorded cgroup v2 and, on request, that it is empty.
pub trait CgroupVerifier {
    fn verify(&mut self, job: CgroupJob<'_>, empty: bool) -> Result<(), CgroupReadFault>;
}

/// The real read-only verifier; every system but Linux gives `Unsupported`.
pub struct CgroupSystem;

impl CgroupVerifier for CgroupSystem {
    fn verify(&mut self, job: CgroupJob<'_>, empty: bool) -> Result<(), CgroupReadFault> {
        #[cfg(target_os = "linux")]
        {
            let mut source = open_cgroup_directory(job)?;
            if empty {
                cgroup_empty_events(&mut source)?;
            }
            cgroup_same(job.identity, &mut source)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (job, empty);
            Err(CgroupReadFault::Unsupported)
        }
    }
}

/// The changing steps, done by the trusted caller and never by this crate.
///
/// The caller owns the private delegated parent and guarantees that:
/// - `make_child` exclusively creates exactly one new directory, returns the identity
///   of that directory, and gives `Exists` for a taken name without touching it;
/// - `open_procs` opens `cgroup.procs` of the given child only;
/// - `remove_child` itself compares the identity relative to the pinned parent and
///   removes only an empty directory, never recursively: a gap remains between the
///   check here and the removal;
/// - `JobCgroup::read_peak` is called only after the trusted completion of the job.
///
/// The product has no implementation of this trait and job placement is not connected;
/// the full cycle is proven only on a fake implementation.
pub trait CgroupLifecycle {
    type Procs;

    fn make_child(
        &mut self,
        parent: CgroupJob<'_>,
        name: &str,
    ) -> Result<CgroupIdentity, CgroupLifecycleFault>;

    fn open_procs(&mut self, child: CgroupJob<'_>) -> Result<Self::Procs, CgroupLifecycleFault>;

    fn remove_child(
        &mut self,
        parent: CgroupJob<'_>,
        name: &str,
        identity: CgroupIdentity,
    ) -> Result<(), CgroupLifecycleFault>;
}

/// One created job cgroup with the identities recorded at its creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobCgroup {
    parent_path: PathBuf,
    parent_identity: CgroupIdentity,
    name: String,
    path: PathBuf,
    identity: CgroupIdentity,
}

fn cgroup_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    name.len() <= 64
        && name.bytes().next().is_some_and(plain)
        && name.bytes().all(|b| plain(b) || b == b'-' || b == b'_')
}

/// Creates one fresh child of the given private parent through the caller's lifecycle.
///
/// A refusal after the creation removes nothing: the new group stays in place, because
/// what stands under its name is no longer proven to be ours.
pub fn create_job_cgroup<L: CgroupLifecycle>(
    parent: CgroupJob<'_>,
    name: &str,
    verifier: &mut dyn CgroupVerifier,
    lifecycle: &mut L,
) -> Result<JobCgroup, CgroupLifecycleFault> {
    if parent.ownership == CgroupOwnership::Shared {
        let fault = CgroupReadFault::Sample(CgroupFault::Shared);
        return Err(CgroupLifecycleFault::Read(fault));
    }
    if !parent.path.is_absolute() {
        return Err(CgroupLifecycleFault::Read(CgroupReadFault::Invalid));
    }
    if !cgroup_name(name) {
        return Err(CgroupLifecycleFault::Name);
    }
    verifier
        .verify(parent, false)
        .map_err(CgroupLifecycleFault::Read)?;
    let identity = lifecycle.make_child(parent, name)?;
    if identity.device != parent.identity.device || identity == parent.identity {
        return Err(CgroupLifecycleFault::Read(CgroupReadFault::Substituted));
    }
    let job = JobCgroup {
        parent_path: parent.path.to_owned(),
        parent_identity: parent.identity,
        name: name.to_owned(),
        path: parent.path.join(name),
        identity,
    };
    job.check(verifier)?;
    Ok(job)
}

impl JobCgroup {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn identity(&self) -> CgroupIdentity {
        self.identity
    }

    fn parent(&self) -> CgroupJob<'_> {
        CgroupJob {
            ownership: CgroupOwnership::Dedicated,
            path: &self.parent_path,
            identity: self.parent_identity,
        }
    }

    fn child(&self) -> CgroupJob<'_> {
        CgroupJob {
            ownership: CgroupOwnership::Dedicated,
            path: &self.path,
            identity: self.identity,
        }
    }

    /// The parent is still the recorded one and the child is ours and empty.
    fn check(&self, verifier: &mut dyn CgroupVerifier) -> Result<(), CgroupLifecycleFault> {
        verifier
            .verify(self.parent(), false)
            .and_then(|()| verifier.verify(self.child(), true))
            .map_err(CgroupLifecycleFault::Read)
    }

    /// The caller's `cgroup.procs` handle for a future placement; nothing is written here.
    pub fn procs<L: CgroupLifecycle>(
        &self,
        verifier: &mut dyn CgroupVerifier,
        lifecycle: &mut L,
    ) -> Result<L::Procs, CgroupLifecycleFault> {
        self.check(verifier)?;
        let procs = lifecycle.open_procs(self.child())?;
        verifier
            .verify(self.child(), true)
            .map_err(CgroupLifecycleFault::Read)?;
        Ok(procs)
    }

    /// The memory peak; call it only after the trusted completion of the job.
    pub fn read_peak(&self) -> Result<u64, CgroupReadFault> {
        read_cgroup_peak(self.child())
    }

    /// Removes only this group, still identical and empty, never recursively.
    pub fn remove<L: CgroupLifecycle>(
        &self,
        verifier: &mut dyn CgroupVerifier,
        lifecycle: &mut L,
    ) -> Result<(), CgroupLifecycleFault> {
        self.check(verifier)?;
        lifecycle.remove_child(self.parent(), &self.name, self.identity)
    }
}
