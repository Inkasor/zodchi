//! Durable job publication and the detached worker that runs one job.

use crate::{provider, store, Res};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[path = "slots.rs"]
mod slots;

const SETTLE: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(25);
const SECRETS: [&str; 4] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
];
const TELEMETRY: [&str; 3] = ["tokens", "actualModels", "acceptedAt"];
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Publishes the job once per key and starts a worker while it is queued.
pub fn submit(context: &Path, key: &str, request: Value, images: &[Vec<u8>]) -> Res<()> {
    let dir = store::dir(context, key)?;
    let sha = store::digest(request.to_string().as_bytes());
    let files = attached(&dir, &request, images)?;
    let final_path = dir.join("final.json");
    if final_path.exists() {
        return replay(&final_path, &sha, key);
    }
    let job_path = dir.join("job.json");
    if !job_path.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("Cannot create job folder, {e}"))?;
        let request_path = dir.join("request.json");
        if !store::publish(&request_path, &request)?
            && store::digest(settle(&request_path)?.to_string().as_bytes()) != sha
        {
            return Err(conflict(key));
        }
        for (path, bytes) in files {
            put(&path, bytes)?;
        }
        store::publish(&job_path, &queued(key, &sha, &request))?;
    }
    let job = settle(&job_path)?;
    if final_path.exists() {
        return replay(&final_path, &sha, key);
    }
    if job["requestSha256"] != sha.as_str() {
        return Err(conflict(key));
    }
    if job["status"] == "queued" {
        spawn(context, key, request["paid"].as_bool().unwrap_or(false))?;
    }
    Ok(())
}

/// Runs one queued job under an exclusive worker lock and records its final state.
pub fn work(context: &Path, key: &str) -> Res<()> {
    let dir = store::dir(context, key)?;
    let final_path = dir.join("final.json");
    if final_path.exists() {
        return Ok(());
    }
    let lock = json!({ "pid": std::process::id() });
    if !store::publish(&dir.join("worker.lock"), &lock)? {
        return Ok(());
    }
    let path = dir.join("job.json");
    let mut job = store::read(&path)?;
    if job["status"] != "queued" {
        return Ok(());
    }
    let _slot = match store::home().and_then(|home| slots::wait(&home, &dir)) {
        Ok(Some(slot)) => slot,
        Ok(None) => return Ok(()),
        Err(error) => return fail(&dir, job, error),
    };
    job = store::read(&path)?;
    if job["status"] != "queued" || final_path.exists() {
        return Ok(());
    }
    let request = match verified(&dir, &job) {
        Ok(request) => request,
        Err(error) => return fail(&dir, job, error),
    };
    for field in ["startedAt", "turnRequestedAt"] {
        job["status"] = json!("running");
        job[field] = json!(store::now());
        match advance(&path, &job) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(error) => return fail(&dir, job, error),
        }
    }
    if final_path.exists() {
        return Ok(());
    }
    let started = Instant::now();
    match provider::call(&dir, &request) {
        Ok(output) => {
            let duration = started.elapsed().as_millis() as u64;
            for field in TELEMETRY {
                if let Some(value) = output.get(field) {
                    job[field] = value.clone();
                }
            }
            let mut result = output["result"].clone();
            if let Some(map) = result.as_object_mut() {
                map.insert("durationMs".into(), json!(duration));
            }
            job["status"] = json!("succeeded");
            job["result"] = result;
        }
        Err(error) => {
            job["status"] = json!("failed");
            job["error"] = json!(scrub(error, &request));
        }
    }
    store::finish(&dir, job).map(|_| ())
}

fn replay(path: &Path, sha: &str, key: &str) -> Res<()> {
    if settle(path)?["requestSha256"] == sha {
        Ok(())
    } else {
        Err(conflict(key))
    }
}

fn conflict(key: &str) -> String {
    format!("Key {key} already belongs to a different request")
}

fn queued(key: &str, sha: &str, request: &Value) -> Value {
    let role = &request["role"];
    let pick = |name: &str| role.get(name).cloned().unwrap_or(Value::Null);
    let name = role
        .as_str()
        .map_or_else(|| pick("name"), |name| json!(name));
    let provider = if role["kind"] == "decisions" {
        json!("decisions")
    } else {
        request
            .get("provider")
            .or_else(|| role.get("provider"))
            .cloned()
            .unwrap_or_else(|| json!("codex"))
    };
    let timeout_ms = role
        .get("timeoutMin")
        .map_or(Some(30.0), Value::as_f64)
        .filter(|minutes| *minutes > 0.0 && *minutes <= 1440.0)
        .map(|minutes| ((minutes * 60_000.0) as u64).max(1));
    json!({
        "key": key,
        "status": "queued",
        "requestSha256": sha,
        "role": name,
        "model": pick("model"),
        "effort": pick("effort"),
        "provider": provider,
        "kind": pick("kind"),
        "mode": pick("mode"),
        "createdAt": store::now(),
        "startedAt": null,
        "finishedAt": null,
        "turnRequestedAt": null,
        "acceptedAt": null,
        "timeoutMs": timeout_ms,
        "result": null,
        "error": null
    })
}

fn settle(path: &Path) -> Res<Value> {
    let started = Instant::now();
    loop {
        match store::read(path) {
            Ok(value) => return Ok(value),
            Err(error) if started.elapsed() >= SETTLE => return Err(error),
            Err(_) => thread::sleep(STEP),
        }
    }
}

fn entries(request: &Value) -> &[Value] {
    request["images"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn same(meta: &Value, bytes: &[u8]) -> bool {
    meta["bytes"].as_u64() == Some(bytes.len() as u64)
        && meta["sha256"].as_str() == Some(store::digest(bytes).as_str())
}

fn image(dir: &Path, meta: &Value) -> Res<PathBuf> {
    let ext = meta["ext"].as_str().filter(|ext| {
        (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
    });
    match (meta["index"].as_u64(), ext) {
        (Some(index), Some(ext)) => Ok(dir.join(format!("in-{index}.{ext}"))),
        _ => Err("Request image entry is malformed".into()),
    }
}

fn attached<'a>(
    dir: &Path,
    request: &Value,
    images: &'a [Vec<u8>],
) -> Res<Vec<(PathBuf, &'a [u8])>> {
    let list = entries(request);
    if list.len() != images.len() {
        return Err("Request images do not match the attached files".into());
    }
    list.iter()
        .zip(images)
        .map(|(meta, bytes)| {
            if same(meta, bytes) {
                Ok((image(dir, meta)?, bytes.as_slice()))
            } else {
                Err("Request image metadata does not match its file".into())
            }
        })
        .collect()
}

fn stamp() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{}-{nanos}-{next}", std::process::id())
}

fn put(path: &Path, bytes: &[u8]) -> Res<()> {
    let broken = |e: io::Error| format!("Cannot store {}, {e}", path.display());
    if path.exists() {
        return keep(path, bytes);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(broken)?;
    }
    let temp = path.with_extension(format!("{}.tmp", stamp()));
    fs::write(&temp, bytes).map_err(broken)?;
    let linked = fs::hard_link(&temp, path);
    let _ = fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => keep(path, bytes),
        Err(e) => Err(broken(e)),
    }
}

fn keep(path: &Path, bytes: &[u8]) -> Res<()> {
    match fs::read(path) {
        Ok(stored) if stored == bytes => Ok(()),
        Ok(_) => Err(format!(
            "Stored image {} differs from the request",
            path.display()
        )),
        Err(e) => Err(format!("Cannot read stored image {}, {e}", path.display())),
    }
}

fn spawn(context: &Path, key: &str, paid: bool) -> Res<()> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Cannot locate the gateway executable, {e}"))?;
    let context = if context.is_absolute() {
        context.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Cannot resolve the context folder, {e}"))?
            .join(context)
    };
    let mut command = Command::new(exe);
    command
        .arg("work")
        .arg("--context")
        .arg(&context)
        .args(["--key", key])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !paid {
        for name in SECRETS {
            command.env_remove(name);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
        .spawn()
        .map(|_detached| ())
        .map_err(|e| format!("Cannot start the job worker, {e}"))
}

fn verified(dir: &Path, job: &Value) -> Res<Value> {
    let request = store::read(&dir.join("request.json"))?;
    if job["requestSha256"] != store::digest(request.to_string().as_bytes()).as_str() {
        return Err("Stored request does not match its requestSha256".into());
    }
    for meta in entries(&request) {
        let path = image(dir, meta)?;
        let bytes = fs::read(&path)
            .map_err(|e| format!("Cannot read stored image {}, {e}", path.display()))?;
        if !same(meta, &bytes) {
            return Err(format!(
                "Stored image {} does not match the request",
                path.display()
            ));
        }
    }
    Ok(request)
}

fn advance(path: &Path, job: &Value) -> Res<bool> {
    let current = store::read(path)?;
    if !matches!(current["status"].as_str(), Some("queued" | "running")) {
        return Ok(false);
    }
    store::write(path, job).map(|()| true)
}

fn fail(dir: &Path, mut job: Value, error: String) -> Res<()> {
    job["status"] = json!("failed");
    job["error"] = json!(error);
    store::finish(dir, job).map(|_| ())
}

fn scrub(error: String, request: &Value) -> String {
    let error = match request["prompt"].as_str() {
        Some(prompt) if !prompt.trim().is_empty() && error.contains(prompt) => {
            error.replace(prompt, "[prompt]")
        }
        _ => error,
    };
    if error.trim().is_empty() {
        "Provider call failed without a message".into()
    } else {
        error
    }
}
