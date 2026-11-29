use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{copy_flow_files, FlowWorld},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub fn flow_incident_triage_fixture_bad_adapter(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    run_fixture(bin, out, scratch, "bad-adapter")
}

pub fn flow_incident_triage_fixture_access_in_gap(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    run_fixture(bin, out, scratch, "access-in-gap")
}

pub fn flow_incident_triage_fixture_agent_capability(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    run_fixture(bin, out, scratch, "agent-capability")
}

fn run_fixture(bin: &Path, out: &Path, scratch: Option<&Path>, name: &str) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        &format!("flow-incident-triage-fixture-{name}"),
        &format!("incident-fixture-{name}"),
        |w, exe, observations| exercise_fixture(w, exe, observations, name),
    )
}

fn read_json(file: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

fn node_executable() -> io::Result<PathBuf> {
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let paths = env::var_os("PATH").unwrap_or_default();
    let node = env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{name} is required on PATH"),
            )
        })?;
    real_path(&node)
}

fn exercise_fixture(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    name: &str,
) -> io::Result<()> {
    let flow = FlowWorld::create(w)?;
    let checkout = w.checkout()?;
    let fixture = checkout.join("scripts/e2e/fixtures/incident-triage");
    let cases = fixture.join("cases");
    let case = cases.join(name);
    let spec = read_json(&case.join("case.json"))?;
    let expect = &spec["expect"];
    let no_revision = expect["noRevision"] == true;

    let local_fixture = w.dir.join("fixture");
    let adapter_from = spec["adapterFrom"].as_str().unwrap_or(name);
    copy_flow_files(&cases.join(adapter_from), &local_fixture)?;
    let adapter_file = local_fixture.join("adapter.json");
    let mut adapter = read_json(&adapter_file)?;
    let node = node_executable()?;
    let product = fixture.join("product.mjs");
    if let Some(operations) = adapter.get_mut("operations").and_then(Value::as_object_mut) {
        for operation in operations.values_mut() {
            if operation["argv"][0] == "node" && operation["argv"][1] == "../../product.mjs" {
                operation["argv"][0] = json!(node);
                operation["argv"][1] = json!(product);
            }
        }
    }
    fs::write(&adapter_file, serde_json::to_vec(&adapter)?)?;

    // The flow fake serves per-step answers. The native gateway fake has no such mode.
    let fake = w.dir.join("incident-fake-codex.mjs");
    let source = fs::read_to_string(checkout.join("scripts/e2e/fake-codex-flow.mjs"))?;
    fs::write(
        &fake,
        source.replacen(
            "(?:code-package|branch-review|design-brief)",
            "(?:code-package|branch-review|design-brief|incident-triage)",
            1,
        ),
    )?;
    if !no_revision {
        flow.answer("classify", &read_json(&case.join("classification.json"))?)?;
    }

    let tmp = w.dir.join("incident");
    let input = w.dir.join("args.json");
    // The E2E callback supplies this model even when case.json has a models field.
    fs::write(
        &input,
        serde_json::to_vec(&json!({
            "repo": flow.repo,
            "incident": format!("case-{name}"),
            "adapter": adapter_file,
            "tmp": tmp,
            "report": spec["report"],
            "params": spec["params"],
            "models": {"architect": {"candidates": [
                {"provider": "codex", "model": "fake-architect", "effort": "high"}
            ]}},
        }))?,
    )?;
    observe(
        w,
        observations,
        "adapterBeforeRun",
        read_json(&adapter_file)?,
    );
    observe(w, observations, "argsBeforeRun", read_json(&input)?);
    let argv = [
        "flow".into(),
        "incident-triage".into(),
        "--args".into(),
        input.to_string_lossy().into_owned(),
    ];
    let cwd = w.dir.clone();
    let fake_path = fake.to_string_lossy();
    let (code, stdout, _) =
        w.command_with_env(exe, &argv, &cwd, &[("ZODCHI_CODEX_BIN", &fake_path)])?;
    if no_revision {
        w.assertion("invalid fixture adapter is refused".into(), code == 2)?;
        let incident_exists = tmp.try_exists()?;
        observe(w, observations, "incidentExists", json!(incident_exists));
        let refused_before_work = !incident_exists && {
            let steps = flow.steps()?;
            observe(w, observations, "steps", json!(steps));
            steps.is_empty()
        };
        return w.assertion(
            "refusal precedes reads and model calls".into(),
            refused_before_work,
        );
    }

    let result: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    w.assertion(
        "fixture reaches its expected state".into(),
        result["state"].is_string() && result["state"] == expect["state"],
    )?;
    if let Some(route) = expect["route"].as_str().filter(|route| !route.is_empty()) {
        w.assertion(
            "fixture reaches its expected route".into(),
            result["route"] == route,
        )?;
    }

    let revision = tmp.join("rev-1");
    let evidence = read_json(&revision.join("evidence.json"))?;
    observe(w, observations, "evidenceItems", evidence["items"].clone());
    let classification = read_json(&revision.join("classification.json"))?;
    observe(
        w,
        observations,
        "classificationRefusals",
        classification["refused"].clone(),
    );
    observe(
        w,
        observations,
        "classificationGaps",
        classification["gaps"].clone(),
    );
    let draft = fs::read_to_string(revision.join("draft.md"))?;
    observe(w, observations, "draft", json!(draft));

    if let Some(outcomes) = expect["outcomes"].as_object() {
        for (id, outcome) in outcomes {
            let item = evidence["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| item["id"].as_str() == Some(id.as_str()));
            w.assertion(
                format!("{id} outcome"),
                item.is_some_and(|item| item.get("outcome") == Some(outcome)),
            )?;
        }
    }
    let refuses = |text: &str| {
        classification["refused"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|reason| reason.contains(text))
    };
    if name == "access-in-gap" {
        w.assertion(
            "the access request is refused".into(),
            refuses("asks for access"),
        )?;
    } else {
        for text in expected_strings(&expect["refusedIncludes"]) {
            w.assertion(format!("refusal includes {text}"), refuses(text))?;
        }
    }
    for text in expected_strings(&expect["draftIncludes"]) {
        w.assertion(format!("draft includes {text}"), draft.contains(text))?;
    }
    for id in expected_strings(&expect["gapFor"]) {
        let covered = classification["gaps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|gap| expected_strings(&gap["evidence"]).any(|evidence| evidence == id));
        w.assertion(format!("gap covers {id}"), covered)?;
    }
    let steps = flow.steps()?;
    observe(w, observations, "steps", json!(steps));
    w.assertion(
        "one classifier call and no follow-on dispatch".into(),
        steps == ["classify"],
    )?;
    let locked = tmp.join(".lock").try_exists()?;
    observe(w, observations, "lockExists", json!(locked));
    w.assertion("final revision releases its lock".into(), !locked)
}

fn expected_strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}
