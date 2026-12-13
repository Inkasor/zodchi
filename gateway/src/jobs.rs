//! Job commands of the v2 CLI with the shipping zodchi-gateway contract for run, work and status.

use crate::{queue, roles, store, Res};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io::Read,
    path::Path,
    thread,
    time::{Duration, Instant},
};

const MAX_IMAGES: usize = 8;
const MAX_IMAGE_BYTES: usize = 20 << 20;
const MAX_PROMPT_BYTES: usize = 1 << 20;

/// Runs `args[0]` as run, work or status with the rest as its flags, without the executable.
pub fn dispatch(args: &[OsString]) -> Res<u8> {
    if args.iter().any(|a| a.to_str().is_none()) {
        return Err("non-unicode argument".into());
    }
    let mut rest = args.iter().filter_map(|a| a.to_str());
    let cmd = rest.next().unwrap_or("");
    if !matches!(cmd, "run" | "work" | "status") {
        return Err("expected run --context DIR --key KEY --role ROLE --prompt FILE".into());
    }
    let mut flags = BTreeMap::new();
    let mut images = Vec::new();
    while let Some(k) = rest.next() {
        let v = match k {
            "--answer" | "--paid" => "",
            "--context" | "--key" | "--provider" | "--model" | "--effort" | "--role"
            | "--prompt" | "--questions" | "--image" | "--wait-sec" => match rest.next() {
                Some(s) if !s.is_empty() && !s.starts_with("--") => s,
                _ => return Err("missing option value".into()),
            },
            _ => return Err("unknown gateway option".into()),
        };
        if k == "--image" {
            images.push(v)
        } else if flags.insert(k, v).is_some() {
            return Err("duplicate option".into());
        }
    }
    let get = |k: &str| flags.get(k).copied().unwrap_or("");
    let (context, key) = (Path::new(get("--context")), get("--key"));
    if key.is_empty() || context.as_os_str().is_empty() {
        return Err("context and key required".into());
    }
    if cmd != "run" && (flags.len() != 2 || !images.is_empty()) {
        return Err(if cmd == "work" {
            "unexpected worker arguments"
        } else {
            "unexpected status arguments"
        }
        .into());
    }
    let secs = match get("--wait-sec") {
        "" => 540,
        s => match s.parse::<u64>() {
            Ok(n) if n <= 3600 => n,
            _ => return Err("invalid wait".into()),
        },
    };
    let provider = match get("--provider") {
        "" | "codex" => "codex",
        "claude" if flags.contains_key("--model") => "claude",
        _ => return Err("invalid provider or missing model".into()),
    };
    let job_dir = store::dir(context, key)?;
    match cmd {
        "work" => {
            queue::work(context, key)?;
            return Ok(0);
        }
        "status" => {
            println!("{}", store::status(&job_dir)?);
            return Ok(0);
        }
        _ => {}
    }
    let (image_info, image_bytes) = load_images(&images)?;
    let questions = match flags.get("--questions") {
        Some(path) => {
            let bytes = fs::read(path).map_err(|e| format!("cannot read questions ({e})"))?;
            Some(serde_json::from_slice(&bytes).map_err(|_| "invalid questions")?)
        }
        None => None,
    };
    let paid = flags.contains_key("--paid");
    let role = roles::load(
        context,
        get("--role"),
        flags.get("--model").copied(),
        flags.get("--effort").copied(),
        questions,
        provider,
        paid,
    )?;
    if role["mode"] != "expert" || role["fast"] == true {
        return Err("only standard expert requests are supported".into());
    }
    let mut request = json!({
        "role": role,
        "prompt": load_prompt(get("--prompt"))?,
        "images": image_info,
        "credits": false,
        "paid": paid,
        "resume": null,
    });
    if provider == "claude" {
        request["provider"] = json!(provider);
    }
    queue::submit(context, key, request, &image_bytes)?;
    let done = wait(&job_dir, Duration::from_secs(secs))?;
    let answer = flags.contains_key("--answer");
    if !answer {
        println!("{done}")
    }
    if is_running(&done) {
        return Ok(3);
    }
    if done["status"] != "succeeded" {
        return Err(done["error"].as_str().unwrap_or("gateway failed").into());
    }
    if answer {
        let result = &done["result"];
        if !result["data"].is_null() {
            println!("{}", result["data"])
        } else if let Some(text) = result["text"].as_str() {
            print!("{text}")
        } else {
            return Err("missing answer".into());
        }
    }
    Ok(0)
}

fn load_prompt(path: &str) -> Res<String> {
    if path.is_empty() {
        return Err("prompt file required".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_PROMPT_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("cannot read prompt ({e})"))?;
    if bytes.len() > MAX_PROMPT_BYTES {
        return Err("prompt exceeds 1 MiB".into());
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "cannot read prompt (stream did not contain valid UTF-8)")?
        .trim_end();
    if text.is_empty() {
        return Err("prompt is blank".into());
    }
    let prompt = format!("{text}\n");
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err("prompt exceeds 1 MiB".into());
    }
    Ok(prompt)
}

fn load_images(paths: &[&str]) -> Res<(Vec<Value>, Vec<Vec<u8>>)> {
    if paths.len() > MAX_IMAGES {
        return Err("at most 8 images are allowed".into());
    }
    let mut info = Vec::new();
    let mut blobs = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(MAX_IMAGE_BYTES as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("cannot read image {path} ({e})"))?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!("image exceeds 20 MiB ({path})"));
        }
        let ext =
            image_ext(&bytes).ok_or_else(|| format!("image is not png, jpeg or webp ({path})"))?;
        info.push(json!({
            "index": index,
            "ext": ext,
            "bytes": bytes.len(),
            "sha256": store::digest(&bytes),
        }));
        blobs.push(bytes);
    }
    Ok((info, blobs))
}

fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn is_running(job: &Value) -> bool {
    matches!(job["status"].as_str(), Some("queued" | "running"))
}

fn wait(dir: &Path, limit: Duration) -> Res<Value> {
    let start = Instant::now();
    let mut pause = Duration::from_millis(10);
    loop {
        let job = store::status(dir)?;
        let left = limit.saturating_sub(start.elapsed());
        if !is_running(&job) || left.is_zero() {
            return Ok(job);
        }
        thread::sleep(pause.min(left));
        pause = (pause * 2).min(Duration::from_millis(200));
    }
}
