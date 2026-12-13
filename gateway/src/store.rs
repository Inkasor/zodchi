//! Durable job journal with atomic records and recovery of stale jobs.

use crate::Res;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

const JOB: &str = "job.json";
const FINAL: &str = "final.json";
const LOCK: &str = "worker.lock";
const NO_WORKER: &str =
    "No worker started for the job; the model was not asked and nothing was spent.";
const LOST: &str = "The worker stopped after it set out to ask for the model turn; whether the turn ran is unknown.";
const STOPPED: &str = "The worker stopped before it set out to ask for the model turn; the model was not asked and nothing was spent.";
const NOT_OBJECT: &str = "The job record is not a JSON object.";
static SEQ: AtomicU64 = AtomicU64::new(0);
const RETRY_BUDGET: Duration = Duration::from_secs(2);
const RETRY_CAP: Duration = Duration::from_millis(250);

pub fn home() -> Res<PathBuf> {
    if let Some(value) = env::var_os("ZODCHI_HOME").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            return Ok(path);
        }
        return Err("ZODCHI_HOME must be an absolute path.".into());
    }
    ["USERPROFILE", "HOME"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(".zodchi"))
        .ok_or_else(|| "Cannot find the home directory, set ZODCHI_HOME.".to_string())
}

pub fn digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 15)]));
    }
    out
}

pub fn dir(context: &Path, key: &str) -> Res<PathBuf> {
    check_key(key)?;
    let context = fs::canonicalize(context).map_err(|e| {
        format!(
            "Cannot open the context directory {}: {e}",
            context.display()
        )
    })?;
    if !context.is_dir() {
        return Err(format!(
            "The context {} is not a directory.",
            context.display()
        ));
    }
    let hash = digest(context.to_string_lossy().as_bytes());
    let base = home()?.join("local-jobs");
    plain(&base)?;
    let full = base.join(&hash);
    let legacy = plain(&full)?;
    let kept = full.join(key);
    if legacy && plain(&kept)? {
        return Ok(kept);
    }
    let short = base.join(&hash[..16]);
    plain(&short)?;
    let path = short.join(key);
    Ok(if plain(&path)? || !legacy { path } else { kept })
}

fn check_key(key: &str) -> Res<()> {
    let bytes = key.as_bytes();
    let valid = (1..=96).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        && !key.ends_with('.')
        && !reserved(key);
    if valid {
        Ok(())
    } else {
        Err(format!(
            "Invalid job key {key:?}. Use 1 to 96 ASCII letters, digits, dots, underscores or hyphens, start with a letter or digit, do not end with a dot and avoid Windows device names."
        ))
    }
}

fn reserved(key: &str) -> bool {
    let stem = key.split('.').next().unwrap_or(key).to_ascii_uppercase();
    let numbered = stem.len() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.as_bytes()[3].is_ascii_digit();
    numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
}

/// Returns whether a plain directory exists at the path.
fn plain(path: &Path) -> Res<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("Cannot inspect {}: {e}", path.display())),
        Ok(meta) if meta.is_dir() && !reparse(&meta) => Ok(true),
        Ok(_) => Err(format!("{} is not a plain directory.", path.display())),
    }
}

#[cfg(windows)]
fn reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

pub fn now() -> String {
    let t = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

pub fn read(path: &Path) -> Res<Value> {
    load(path)?.ok_or_else(|| format!("Cannot read {}: the file does not exist.", path.display()))
}

pub fn write(path: &Path, v: &Value) -> Res<()> {
    let tmp = stage(path, v)?;
    replace(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Cannot replace {}: {e}", path.display())
    })?;
    sync_parent(path);
    Ok(())
}

pub fn publish(path: &Path, v: &Value) -> Res<bool> {
    let tmp = stage(path, v)?;
    let linked = fs::hard_link(&tmp, path);
    let _ = fs::remove_file(&tmp);
    match linked {
        Ok(()) => {
            sync_parent(path);
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("Cannot publish {}: {e}", path.display())),
    }
}

pub fn status(dir: &Path) -> Res<Value> {
    if let Some(done) = load(&dir.join(FINAL))? {
        return Ok(done);
    }
    let job = load(&dir.join(JOB))?.ok_or("No job with this key in this context.")?;
    reconcile(dir, job)
}

pub fn finish(dir: &Path, mut job: Value) -> Res<Value> {
    if open(&job)? {
        return Err("Only a job with a terminal status can be finished.".into());
    }
    let map = job.as_object_mut().ok_or(NOT_OBJECT)?;
    if map.get("finishedAt").and_then(Value::as_str).is_none() {
        map.insert("finishedAt".into(), now().into());
    }
    for key in ["acceptedAt", "result", "error"] {
        map.entry(key).or_insert(Value::Null);
    }
    let path = dir.join(FINAL);
    let done = if publish(&path, &job)? {
        job
    } else {
        read(&path)?
    };
    let record = dir.join(JOB);
    if load(&record).ok().flatten().as_ref() != Some(&done) {
        write(&record, &done)?;
    }
    Ok(done)
}

fn load(path: &Path) -> Res<Option<Value>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    let text = bytes
        .strip_prefix(&[0xEF_u8, 0xBB, 0xBF])
        .unwrap_or(bytes.as_slice());
    serde_json::from_slice(text)
        .map(Some)
        .map_err(|e| format!("Cannot parse {}: {e}", path.display()))
}

fn stage(path: &Path, v: &Value) -> Res<PathBuf> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(format!("Invalid record path {}.", path.display()));
    };
    fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
    let mut bytes = serde_json::to_vec_pretty(v)
        .map_err(|e| format!("Cannot encode {}: {e}", path.display()))?;
    bytes.push(b'\n');
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.{}.{stamp}.{seq}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    put(&tmp, &bytes).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Cannot write {}: {e}", tmp.display())
    })?;
    Ok(tmp)
}

fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn replace(tmp: &Path, path: &Path) -> std::io::Result<()> {
    retry(|| fs::rename(tmp, path), thread::sleep)
}

/// Repeats a transiently failing rename until the total requested sleep reaches the budget.
fn retry(
    mut rename: impl FnMut() -> std::io::Result<()>,
    mut sleep: impl FnMut(Duration),
) -> std::io::Result<()> {
    let mut left = RETRY_BUDGET;
    let mut delay = Duration::from_millis(10);
    loop {
        match rename() {
            Err(e) if transient(&e) && !left.is_zero() => {
                let wait = delay.min(left);
                sleep(wait);
                left -= wait;
                delay = (delay * 2).min(RETRY_CAP);
            }
            other => return other,
        }
    }
}

/// Matches the Windows codes for access denied, sharing violation and lock violation.
fn transient(e: &std::io::Error) -> bool {
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(unix)]
fn sync_parent(path: &Path) {
    if let Some(Ok(dir)) = path.parent().map(fs::File::open) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent(_: &Path) {}

fn open(job: &Value) -> Res<bool> {
    match job.get("status").and_then(Value::as_str) {
        Some(state) => Ok(matches!(state, "queued" | "running")),
        None => Err("The job record has no status.".into()),
    }
}

fn reconcile(dir: &Path, job: Value) -> Res<Value> {
    if !open(&job)? {
        return finish(dir, job);
    }
    let lock = dir.join(LOCK);
    for _ in 0..2 {
        let Ok(held) = load(&lock) else {
            return Ok(job);
        };
        match held {
            None if !stale(dir, &job) => return Ok(job),
            None => {
                if publish(&lock, &json!({"none": true}))? {
                    return settle(dir, true);
                }
            }
            Some(held) if held.get("none").and_then(Value::as_bool) == Some(true) => {
                return settle(dir, true);
            }
            Some(held) => {
                let pid = held
                    .get("pid")
                    .and_then(Value::as_u64)
                    .and_then(|p| u32::try_from(p).ok())
                    .filter(|&p| p > 0);
                return match pid {
                    Some(pid) if gone(pid) => settle(dir, false),
                    _ => Ok(job),
                };
            }
        }
    }
    Ok(job)
}

fn settle(dir: &Path, no_worker: bool) -> Res<Value> {
    if let Some(done) = load(&dir.join(FINAL))? {
        return Ok(done);
    }
    let mut job = read(&dir.join(JOB))?;
    if open(&job)? {
        let asked = job.get("turnRequestedAt").is_some_and(|t| !t.is_null());
        let (state, error) = if no_worker {
            ("failed", NO_WORKER)
        } else if asked {
            ("unknown", LOST)
        } else {
            ("failed", STOPPED)
        };
        let map = job.as_object_mut().ok_or(NOT_OBJECT)?;
        map.insert("status".into(), state.into());
        map.insert("error".into(), error.into());
    }
    finish(dir, job)
}

fn stale(dir: &Path, job: &Value) -> bool {
    let created = job
        .get("createdAt")
        .and_then(Value::as_str)
        .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok());
    match created {
        Some(created) => OffsetDateTime::now_utc() - created > time::Duration::seconds(60),
        None => fs::metadata(dir.join(JOB))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age > Duration::from_secs(60)),
    }
}

fn gone(pid: u32) -> bool {
    pid != std::process::id() && dead(pid)
}

#[cfg(windows)]
fn dead(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let tool = env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("tasklist.exe"))
        .filter(|tool| tool.is_file())
        .unwrap_or_else(|| PathBuf::from("tasklist.exe"));
    let filter = format!("PID eq {pid}");
    let Ok(out) = Command::new(tool)
        .args(["/FI", filter.as_str(), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
    else {
        return false;
    };
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let row = format!(r#"","{pid}",""#);
    out.status.success() && !text.trim().is_empty() && !text.contains(&row)
}

#[cfg(unix)]
fn dead(pid: u32) -> bool {
    use std::process::{Command, Stdio};
    if Path::new("/proc/self/stat").exists() {
        return match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| matches!(state, 'Z' | 'X')),
            Err(e) => e.kind() == ErrorKind::NotFound,
        };
    }
    let pid = pid.to_string();
    Command::new("ps")
        .args(["-p", pid.as_str(), "-o", "pid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.code() == Some(1) && out.stdout.iter().all(u8::is_ascii_whitespace)
        })
}

#[cfg(not(any(unix, windows)))]
fn dead(_: u32) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::io::Error;

    fn run(code: i32, failures: usize) -> (std::io::Result<()>, usize, Vec<Duration>) {
        let mut calls = 0;
        let mut slept = Vec::new();
        let result = retry(
            || {
                calls += 1;
                if calls <= failures {
                    Err(Error::from_raw_os_error(code))
                } else {
                    Ok(())
                }
            },
            |wait| slept.push(wait),
        );
        (result, calls, slept)
    }

    #[test]
    fn transient_errors_recover_after_more_than_ten_failures() {
        for code in [5, 32, 33] {
            let (result, calls, slept) = run(code, 11);
            assert!(result.is_ok());
            assert_eq!(calls, 12);
            let expected = [10, 20, 40, 80, 160, 250, 250, 250, 250, 250, 250];
            assert_eq!(slept, expected.map(Duration::from_millis));
        }
    }

    #[test]
    fn persistent_transient_error_stops_at_the_budget() {
        for code in [5, 32, 33] {
            let (result, calls, slept) = run(code, usize::MAX);
            assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
            assert_eq!(calls, slept.len() + 1);
            assert_eq!(slept.iter().sum::<Duration>(), RETRY_BUDGET);
            assert!(slept.iter().all(|wait| *wait <= RETRY_CAP));
        }
    }

    #[test]
    fn hard_error_is_returned_at_once() {
        for code in [2, 3, 17, 112] {
            let (result, calls, slept) = run(code, usize::MAX);
            assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
            assert_eq!(calls, 1);
            assert!(slept.is_empty());
        }
    }
}
