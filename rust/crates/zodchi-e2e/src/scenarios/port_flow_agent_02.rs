use super::{observe, record_flow};
use crate::{flow_world::FlowWorld, harness::real_path};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

pub fn flow_agent_prerequisite_module(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    blocked_writer(
        bin,
        out,
        scratch,
        "flow-agent-prerequisite-module",
        "Error [ERR_MODULE_NOT_FOUND]: missing package",
        Some("ERR_MODULE_NOT_FOUND"),
    )
}

pub fn flow_agent_prerequisite_browser(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    blocked_writer(
        bin,
        out,
        scratch,
        "flow-agent-prerequisite-browser",
        "browserType.launch: Executable doesn't exist at /missing/chromium",
        Some("missing browser executable"),
    )
}

pub fn flow_agent_prerequisite_junction(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    blocked_writer(
        bin,
        out,
        scratch,
        "flow-agent-prerequisite-junction",
        "EPERM: junction creation refused",
        None,
    )
}

pub fn flow_agent_prerequisite_separate_errors(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    blocked_writer(
        bin,
        out,
        scratch,
        "flow-agent-prerequisite-separate-errors",
        "browserType.launch: Permission denied\nOther tool: Executable doesn't exist at /unrelated",
        None,
    )
}

fn blocked_writer(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    output: &str,
    expected_hint: Option<&str>,
) -> io::Result<()> {
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let check = json!({"command": "node test.mjs", "exitCode": 1, "result": output});
        f.answer(
            "write",
            &json!({
                "status": "blocked",
                "flowWrites": {},
                "summary": "Unable to continue",
                "criteria": [],
                "questions": [],
                "changedFiles": [],
                "checks": [&check],
            }),
        )?;
        let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
        f.args(&args, &json!({"mode": "agent"}))?;
        let (code, result) = f.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);

        w.assertion(
            "the original blocked outcome is retained".into(),
            code == 2 && result["status"] == "waiting",
        )?;
        let hint = &result["prerequisiteHint"];
        w.assertion(
            "only explicit prerequisite evidence gets a hint".into(),
            hint_is_truthy(hint) == expected_hint.is_some(),
        )?;
        if let Some(expected) = expected_hint {
            w.assertion(
                "the hint identifies the prerequisite".into(),
                hint.as_str().is_some_and(|text| text.contains(expected)),
            )?;
        }

        let journal = result["journal"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing journal path in Flow output"))?;
        let events_file = real_path(&Path::new(journal).join("events.jsonl"))?;
        if !events_file.starts_with(real_path(&w.zhome)?.join("flows")) {
            return Err(io::Error::other(
                "journal resolves outside the fixture flows directory",
            ));
        }
        let events = read_rows(&events_file)?;
        let receipt = events
            .iter()
            .find(|event| event["kind"] == "done" && event["step"] == "write")
            .map(|event| &event["result"]["checks"][0])
            .unwrap_or(&Value::Null);
        observe(w, observations, "writerCheckReceipt", receipt.clone());
        w.assertion(
            "the check receipt remains unchanged".into(),
            serde_json::to_vec(receipt)? == serde_json::to_vec(&check)?,
        )?;

        let turns = read_rows(&f.codex.join("fake-turns.jsonl"))?;
        observe(w, observations, "writerTurnCount", json!(turns.len()));
        w.assertion(
            "the failed check does not trigger another model turn".into(),
            turns.len() == 1,
        )
    })
}

fn hint_is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn read_rows(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .trim()
        .split('\n')
        .map(|row| serde_json::from_str(row).map_err(Into::into))
        .collect()
}
