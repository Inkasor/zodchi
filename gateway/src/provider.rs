//! Routes one request to its provider and returns the common result envelope.

use serde_json::{json, Value};
use std::{path::Path, time::Duration};

#[path = "codex.rs"]
pub(crate) mod codex;
#[path = "decisions.rs"]
pub(crate) mod decisions;
#[path = "schema.rs"]
mod schema;

pub fn call(dir: &Path, request: &Value) -> crate::Res<Value> {
    if request["role"]["kind"] == "decisions" {
        return decisions::call(dir, request);
    }
    match request.get("provider") {
        None => codex::call(dir, request),
        Some(name) if name == "claude" => claude(dir, request),
        Some(_) => Err("unsupported provider".to_owned()),
    }
}

fn claude(dir: &Path, request: &Value) -> crate::Res<Value> {
    let flow = crate::store::read(&crate::store::home()?.join("flow.json"))?;
    if !claude_enabled(&flow) {
        return Err("claude is not enabled in flow.json".to_owned());
    }
    let role = &request["role"];
    let timeout = role_timeout(role)?;
    let answer = crate::claude::job(dir, request, timeout)?;
    envelope(&answer, &role["outputSchema"])
}

pub(crate) fn role_timeout(role: &Value) -> crate::Res<Duration> {
    let minutes = match role.get("timeoutMin") {
        None => 30.0,
        Some(value) => value.as_f64().ok_or("role timeoutMin is not a number")?,
    };
    if !(minutes > 0.0 && minutes <= 1440.0) {
        return Err("role timeoutMin is out of range".to_owned());
    }
    // A tiny positive value must not round down to a zero timeout
    Ok(Duration::from_secs_f64(minutes * 60.0).max(Duration::from_nanos(1)))
}

fn claude_enabled(flow: &Value) -> bool {
    flow["claudeExperts"] == true || flow["claude"] == true
}

fn envelope(answer: &Value, schema: &Value) -> crate::Res<Value> {
    let text = answer["text"].as_str().ok_or("claude answer has no text")?;
    let model = answer["model"]
        .as_str()
        .ok_or("claude answer has no model")?;
    let data = schema::answer(text, schema)?;
    let usage = &answer["usage"];
    Ok(json!({
        "result": { "text": text, "data": data },
        "tokens": {
            "inputTokens": usage["input"],
            "outputTokens": usage["output"],
            "cachedInputTokens": usage["cache_read"],
            "cacheCreationInputTokens": usage["cache_write"]
        },
        "actualModels": [model]
    }))
}
