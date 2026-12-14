//! The Decisions API of OpenAI. It answers the questions of the role with probabilities over the
//! prompt and the images of the request. An OpenAI API key from the credential store or from
//! OPENAI_API_KEY pays for it, so a job runs only when it was stored with paid set to true.
//! The system curl carries the call. Its whole
//! configuration, the key header included, goes through stdin, so the key reaches neither argv nor
//! the environment of the child, the disk or the result.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const URL: &str = "https://api.openai.com/v1/decisions";
/// curl reads at most 10 MiB from one config line, and the body travels on one line.
const MAX_CONFIG: usize = 8 * 1024 * 1024;
const UNKNOWN: &str = "Whether the request was charged is unknown.";
const ENV: &str = "OPENAI_API_KEY";
const VAULT_WAIT: Duration = Duration::from_secs(5);
const MISSING: &str = "OPENAI_API_KEY is not set and no key is available from the credential store";

pub fn call(dir: &Path, request: &Value) -> crate::Res<Value> {
    let (body, count, seconds) = prepare(dir, request).map_err(unspent)?;
    let environment = std::env::var(ENV).ok();
    let raw = resolve(journal_home(), stored_key, environment).map_err(unspent)?;
    let key = secret(raw.trim()).map_err(unspent)?;
    let input = config(key, &body.to_string(), seconds);
    if input.len() > MAX_CONFIG {
        return Err(unspent(format!(
            "The request needs {} bytes, more than the {MAX_CONFIG} bytes it may take",
            input.len()
        )));
    }
    let mut cmd = Command::new(crate::platform::curl().map_err(unspent)?);
    // --disable comes first so that no curlrc takes part. The child gets no variable of the
    // worker but SystemRoot on Windows.
    cmd.args(["--disable", "--config", "-"]).env_clear();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
    }
    let limit = Duration::from_secs(seconds + 15);
    let out = crate::process::exchange(cmd, input.as_bytes(), limit).map_err(|e| match e {
        "spawn" => unspent("curl could not be started".into()),
        "timeout" => format!("curl did not finish in time. {UNKNOWN}"),
        other => format!("curl ended without an answer ({other}). {UNKNOWN}"),
    })?;
    let (status, text) = split(&out)?;
    let mut output = envelope(status, &text, key, count)?;
    grade(&mut output, &request["role"]["questions"]);
    Ok(output)
}

fn unspent(error: String) -> String {
    format!("{error}. The Decisions API was not asked and nothing was spent.")
}

/// The Zodchi home by the rule of the legacy config::journal_home. The path is returned as
/// selected, and stored_key makes it canonical before it names the store entry.
pub(crate) fn journal_home() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    home_rule(
        set("ZODCHI_HOME"),
        set("USERPROFILE").or_else(|| set("HOME")),
        std::env::var_os("ZODCHI_TEST_PRIVATE_ROOT"),
    )
}

/// A private test root, when set, admits only a selected home inside it. The home may be
/// missing, and nothing is created.
fn home_rule(
    selected: Option<OsString>,
    user: Option<OsString>,
    private_root: Option<OsString>,
) -> Option<PathBuf> {
    let Some(root) = private_root else {
        return Some(selected.map(PathBuf::from).unwrap_or_else(|| {
            user.map_or_else(|| PathBuf::from("."), PathBuf::from)
                .join(".zodchi")
        }));
    };
    let directory = |path: &Path| {
        if !path.is_absolute() || !path.is_dir() {
            return None;
        }
        path.canonicalize().ok()
    };
    let root = directory(Path::new(&root))?;
    let home = PathBuf::from(selected?);
    let resolved = if std::fs::symlink_metadata(&home).is_err() {
        if !home.is_absolute()
            || home
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return None;
        }
        let mut ancestor = home.as_path();
        while std::fs::symlink_metadata(ancestor).is_err() {
            ancestor = ancestor.parent()?;
        }
        directory(ancestor)?
    } else {
        directory(&home)?
    };
    resolved.starts_with(root).then_some(home)
}

fn usable(key: &str) -> bool {
    !key.trim().is_empty() && !key.chars().any(char::is_control)
}

/// The stored key wins. The environment serves when the store gives no usable key.
fn resolve(
    home: Option<PathBuf>,
    store: impl FnOnce(PathBuf) -> Option<String>,
    environment: Option<String>,
) -> crate::Res<String> {
    home.and_then(store)
        .filter(|key| usable(key))
        .or_else(|| environment.filter(|key| usable(key)))
        .ok_or_else(|| MISSING.to_string())
}

/// The name of the store entry for a canonical home.
fn namespace(home: &Path) -> String {
    let hash = Sha256::digest(home.as_os_str().as_encoded_bytes());
    format!("zodchi-openai-{hash:x}")
}

/// Waits a limited time for a read that may hang on an unlock prompt or a silent service.
fn bounded<T: Send + 'static>(
    wait: Duration,
    read: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let _ = sender.send(read());
        })
        .ok()?;
    receiver.recv_timeout(wait).ok().flatten()
}

/// The key saved for this home. Nothing is written to the store or to the disk.
fn stored_key(home: PathBuf) -> Option<String> {
    bounded(VAULT_WAIT, move || {
        let home = std::fs::canonicalize(home).ok()?;
        crate::platform::credential(&namespace(&home))
    })
}

/// Everything checked before money can be spent. Returns the body of the call, the number of
/// questions and the time allowed in seconds.
fn prepare(dir: &Path, request: &Value) -> crate::Res<(Value, usize, u64)> {
    if request.get("paid") != Some(&Value::Bool(true)) {
        return Err("This decisions job was not submitted with --paid".into());
    }
    let role = request
        .get("role")
        .filter(|r| r.is_object())
        .ok_or("The request carries no role")?;
    if role.get("kind").and_then(Value::as_str) != Some("decisions") {
        return Err("The role of the request is not of kind decisions".into());
    }
    let model = role
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .ok_or("The role names no model")?;
    let questions = role
        .get("questions")
        .and_then(Value::as_array)
        .filter(|q| !q.is_empty())
        .ok_or("The role asks no questions, pass them with --questions")?;
    let seconds = role
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .map(|ms| ms.div_ceil(1000))
        .or_else(|| {
            role.get("timeoutMin")
                .and_then(Value::as_f64)
                .filter(|m| *m > 0.0)
                .map(|m| (m * 60.0).ceil().clamp(1.0, 86_400.0) as u64)
        })
        .filter(|s| *s > 0)
        .ok_or("The role names no timeout")?
        .min(86_400);
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or("The request has no prompt")?;
    let mut content = vec![json!({ "type": "input_text", "text": prompt })];
    let images = request.get("images").and_then(Value::as_array);
    for image in images.map(Vec::as_slice).unwrap_or_default() {
        content.push(picture(dir, image)?);
    }
    let mut input = Vec::new();
    let frame = role.get("instructions").and_then(Value::as_str);
    if let Some(frame) = frame.filter(|t| !t.is_empty()) {
        let text = json!([{ "type": "input_text", "text": frame }]);
        input.push(json!({ "role": "developer", "content": text }));
    }
    input.push(json!({ "role": "user", "content": content }));
    let asked = asked_questions(questions);
    let body = json!({ "model": model, "input": input, "questions": asked });
    Ok((body, questions.len(), seconds))
}

/// The questions as the API gets them. What the rubric expects is not a part of the question.
fn asked_questions(questions: &[Value]) -> Vec<Value> {
    questions
        .iter()
        .map(|q| {
            let mut m = q.as_object().cloned().unwrap_or_default();
            for field in ["expect", "known"] {
                m.remove(field);
            }
            Value::Object(m)
        })
        .collect()
}

/// One attached image, read from the job folder and checked against its size and digest.
fn picture(dir: &Path, image: &Value) -> crate::Res<Value> {
    let index = image
        .get("index")
        .and_then(Value::as_u64)
        .ok_or("An image of the request has no index")?;
    let ext = image.get("ext").and_then(Value::as_str).unwrap_or_default();
    let mime = match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return Err(format!("Image {index} has the unsupported type {ext:?}")),
    };
    let bytes = std::fs::read(dir.join(format!("in-{index}.{ext}")))
        .map_err(|e| format!("Image {index} could not be read, {e}"))?;
    let digest = crate::store::digest(&bytes);
    if image.get("bytes").and_then(Value::as_u64) != Some(bytes.len() as u64)
        || image.get("sha256").and_then(Value::as_str) != Some(digest.as_str())
    {
        return Err(format!(
            "Image {index} on disk is not the one of the request"
        ));
    }
    let data = STANDARD.encode(bytes);
    Ok(json!({ "type": "input_image", "image_url": format!("data:{mime};base64,{data}") }))
}

/// An OpenAI secret key. Its form also keeps it fit for a quoted config line.
fn secret(raw: &str) -> crate::Res<&str> {
    let fits = (20..=512).contains(&raw.len())
        && raw.starts_with("sk-")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if fits {
        Ok(raw)
    } else {
        Err("The API key does not have the form of an OpenAI secret key".into())
    }
}

/// A string quoted the way a curl config file reads it back.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The configuration curl reads from stdin. Only this text carries the key.
fn config(key: &str, body: &str, seconds: u64) -> String {
    let auth = format!("authorization: Bearer {key}");
    let lines = [
        format!("url = {}", quote(URL)),
        "silent".into(),
        "show-error".into(),
        "proto = \"=https\"".into(),
        "max-redirs = 0".into(),
        format!("max-time = {seconds}"),
        format!("header = {}", quote(&auth)),
        "header = \"content-type: application/json\"".into(),
        format!("data-binary = {}", quote(body)),
        "write-out = \"\\n%{http_code}\"".into(),
    ];
    lines.join("\n") + "\n"
}

/// The body curl printed and the HTTP status it wrote after the last newline.
fn split(out: &[u8]) -> crate::Res<(u16, String)> {
    let out = String::from_utf8_lossy(out).into_owned();
    let (body, code) = out.rsplit_once('\n').unwrap_or(("", out.as_str()));
    let status = code
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|c| (100..=599).contains(c))
        .ok_or_else(|| format!("curl gave no HTTP status. {UNKNOWN}"))?;
    Ok((status, body.to_string()))
}

/// The common provider envelope out of the status and the body of the API.
fn envelope(status: u16, text: &str, key: &str, count: usize) -> crate::Res<Value> {
    // The raw body goes no further, only its scrubbed parse does.
    let parsed = serde_json::from_str::<Value>(text)
        .ok()
        .map(|v| scrub(&v, key));
    if !(200..=299).contains(&status) {
        let said: String = match &parsed {
            _ if status == 401 || status == 403 => {
                "it refused the key, its message is not kept".into()
            }
            None if text.trim().is_empty() => "no message".into(),
            None => "a body that is not JSON and is not kept".into(),
            Some(v) => {
                let message = v.pointer("/error/message").and_then(Value::as_str);
                let message = message.map_or_else(|| v.to_string(), String::from);
                quiet(&message, key).chars().take(400).collect()
            }
        };
        return Err(format!("The Decisions API answered {status} with {said}"));
    }
    let fail = |why: &str| {
        format!("The Decisions API accepted the request but {why}. Count it as charged.")
    };
    let answer = parsed
        .filter(Value::is_object)
        .ok_or_else(|| fail("its answer is not a JSON object"))?;
    let answers = answer
        .get("answers")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("its answer holds no answers"))?;
    if answers.len() != count {
        return Err(fail(&format!(
            "it gave {} answers to {count} questions",
            answers.len()
        )));
    }
    for (i, one) in answers.iter().enumerate() {
        if !one.is_object() {
            return Err(fail(&format!("answer {i} is not an object")));
        }
        probabilities(one, false).map_err(|e| fail(&format!("answer {i} {e}")))?;
    }
    let usage = answer.get("usage").unwrap_or(&Value::Null);
    if !usage.is_null() && !usage.is_object() {
        return Err(fail("its usage is not an object"));
    }
    let model = answer.get("model").and_then(Value::as_str);
    let text = Value::Array(answers.clone()).to_string();
    Ok(json!({
        "result": { "text": text, "data": { "model": model, "answers": answers } },
        "tokens": tokens(usage),
        "actualModels": model.into_iter().collect::<Vec<_>>()
    }))
}

/// Adds the verdict of the rubric beside the answers. The expectations never leave this process.
fn grade(output: &mut Value, questions: &Value) {
    let data = &mut output["result"]["data"];
    let judged = data["answers"]
        .as_array()
        .and_then(|answers| verdict(questions, answers));
    if let Some(judged) = judged {
        data["verdict"] = judged;
    }
}

/// None when no question has `expect`. The worst outcome of a question is the outcome of the whole.
fn verdict(questions: &Value, answers: &[Value]) -> Option<Value> {
    const CONFIDENT: f64 = 0.9;
    const SLACK: f64 = 1e-9;
    const OUTCOMES: [&str; 4] = ["fail", "unclear", "known", "pass"];
    let rated: Vec<Value> = questions
        .as_array()?
        .iter()
        .filter_map(|question| {
            let expect = question.get("expect")?;
            let agreement = agreement_with(question, expect, answers);
            let sure = match agreement {
                Some(a) if a >= CONFIDENT - SLACK => "pass",
                Some(a) if a <= 1.0 - CONFIDENT + SLACK => "fail",
                _ => "unclear",
            };
            let known = question.get("known").and_then(Value::as_str);
            let outcome = if known.is_some() && sure != "pass" {
                "known"
            } else {
                sure
            };
            let rounded = agreement.map(|a| {
                let a = (a * 1000.0).round() / 1000.0;
                if a.fract() == 0.0 {
                    json!(a as i64)
                } else {
                    json!(a)
                }
            });
            let mut entry = json!({ "name": question["name"], "outcome": outcome,
                "expect": expect, "agreement": rounded });
            if let Some(known) = known {
                entry["known"] = json!(known);
            }
            Some(entry)
        })
        .collect();
    let outcome = OUTCOMES
        .iter()
        .find(|o| rated.iter().any(|r| r["outcome"] == **o))?;
    Some(json!({ "outcome": outcome, "questions": rated }))
}

/// The probability that the answer to a question is the expected one, or None when the answers
/// do not say.
fn agreement_with(question: &Value, expect: &Value, answers: &[Value]) -> Option<f64> {
    let name = question.get("name");
    let mut found = answers.iter().filter(|a| a.get("name") == name);
    let answer = found.next()?;
    if found.next().is_some() || answer.get("type") != question.get("type") {
        return None;
    }
    let probability = |v: &Value| v.as_f64().filter(|p| (0.0..=1.0).contains(p));
    if question.get("type").and_then(Value::as_str) == Some("predicate") {
        let p = probability(&answer["probability"])?;
        return Some(if expect.as_bool() == Some(true) {
            p
        } else {
            1.0 - p
        });
    }
    let given = answer
        .get("probabilities")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let choices = question
        .get("choices")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let lookup = |wanted: &Value| {
        let entry = given.iter().find(|e| &e["value"] == wanted)?;
        probability(&entry["probability"])
    };
    let repeated = given
        .iter()
        .enumerate()
        .any(|(i, e)| given[..i].iter().any(|o| o["value"] == e["value"]));
    if given.len() != choices.len()
        || repeated
        || choices.iter().any(|c| lookup(&c["value"]).is_none())
    {
        return None;
    }
    let expected = expect
        .as_array()
        .map_or(std::slice::from_ref(expect), Vec::as_slice);
    Some(expected.iter().map(|v| lookup(v).unwrap_or(0.0)).sum())
}

/// Every number under a key that names a probability must lie between 0 and 1.
fn probabilities(value: &Value, inside: bool) -> crate::Res<()> {
    match value {
        Value::Number(n) if inside => match n.as_f64() {
            Some(p) if (0.0..=1.0).contains(&p) => Ok(()),
            _ => Err(format!("holds {n} as a probability, outside 0 to 1")),
        },
        Value::Array(items) => items.iter().try_for_each(|v| probabilities(v, inside)),
        Value::Object(map) => map.iter().try_for_each(|(k, v)| {
            probabilities(v, inside || k.to_ascii_lowercase().contains("probab"))
        }),
        _ => Ok(()),
    }
}

/// The usage of the API under the names of the common envelope.
fn tokens(usage: &Value) -> Value {
    let n = |path: &str| usage.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    json!({
        "inputTokens": n("/input_tokens"),
        "outputTokens": n("/output_tokens"),
        "cachedInputTokens": n("/input_tokens_details/cached_tokens"),
        "cacheCreationInputTokens": n("/input_tokens_details/cache_write_tokens")
    })
}

/// The key removed from a parsed answer, where JSON escapes no longer cover it.
fn scrub(value: &Value, key: &str) -> Value {
    match value {
        Value::String(s) => Value::String(s.replace(key, "***")),
        Value::Array(items) => Value::Array(items.iter().map(|v| scrub(v, key)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.replace(key, "***"), scrub(v, key)))
                .collect::<Map<String, Value>>(),
        ),
        other => other.clone(),
    }
}

/// An error text without the key and without anything shaped like a key, even a shortened one.
fn quiet(text: &str, key: &str) -> String {
    let text = text.replace(key, "***");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("sk-") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 3..];
        let len: usize = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '*'))
            .map(char::len_utf8)
            .sum();
        if len >= 4 {
            out.push_str("***");
            rest = &tail[len..];
        } else {
            out.push_str("sk-");
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}
