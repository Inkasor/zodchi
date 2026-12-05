use super::{binding::LiveBinding, NativePackage};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{ErrorKind, Write},
    path::Path,
};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};
use zodchi_flow::journal::{
    flows_dir,
    owner_delivery::{self, with_package_owner_operation},
    Journal,
};

fn read(path: &Path) -> Result<Value> {
    serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| GatewayError("Invalid channel operation record.".into()))
}

fn create(path: &Path, value: &Value) -> Result<()> {
    create_with_sync(path, value, false, sync_parent)
}

fn create_pending(path: &Path, value: &Value) -> Result<()> {
    create_with_sync(path, value, true, sync_parent)
}

fn sync_parent(parent: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

fn create_with_sync(
    path: &Path,
    value: &Value,
    pending: bool,
    sync: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| GatewayError("Invalid operation path.".into()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(
        serde_json::to_string(value)
            .map_err(|_| GatewayError("Invalid channel operation.".into()))?
            .as_bytes(),
    )?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    if let Err(error) = sync(parent) {
        if pending {
            let _ = fs::remove_file(path);
        }
        return Err(error.into());
    }
    Ok(())
}

fn owned(binding: &LiveBinding, id: &str) -> bool {
    owner_delivery::read(&binding.home, id, &binding.owner).is_ok()
}

fn run_directories(binding: &LiveBinding) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let entries = match fs::read_dir(flows_dir(&binding.home)) {
        Ok(entries) => entries,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(ids)
        }
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .filter(|id| zodchi_flow::journal::is_run_id(id))
        else {
            continue;
        };
        if entry.file_type()?.is_dir() {
            ids.insert(id.to_owned());
        }
    }
    Ok(ids)
}

fn owned_descriptor(binding: &LiveBinding, id: &str) -> Result<Option<Value>> {
    let path = flows_dir(&binding.home).join(id).join("run.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let (_, run) = Journal::open(&binding.home, id)?;
    let ours = run["workflow"] == "code-package"
        && run["ownerDelivery"]["host"] == "claude-code"
        && run["ownerDelivery"]["conversationId"].as_str() == Some(binding.owner.conversation_id());
    Ok(ours.then_some(run))
}

fn finish_pending(binding: &LiveBinding, pending: &Value, result: &Value) -> Result<()> {
    let id = result["runId"]
        .as_str()
        .ok_or_else(|| GatewayError("Start outcome is unresolved.".into()))?;
    if !owned(binding, id) {
        return fail("Start outcome is unresolved.");
    }
    let key = pending["key"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid operation record.".into()))?;
    let path = binding.dir.join(format!("operation-{key}.json"));
    if path.exists() {
        let record = read(&path)?;
        if record["request"] != pending["request"] || record["result"]["runId"] != result["runId"] {
            return fail("Operation ID belongs to a different outcome.");
        }
    } else {
        create(
            &path,
            &json!({"request": pending["request"], "result": result}),
        )?;
    }
    fs::remove_file(binding.dir.join("pending-start.json"))?;
    Ok(())
}

fn pending_candidate(binding: &LiveBinding, pending: &Value) -> Result<Option<String>> {
    let before: BTreeSet<_> = pending["before"]
        .as_array()
        .ok_or_else(|| GatewayError("Invalid pending start.".into()))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|id| zodchi_flow::journal::is_run_id(id))
                .map(str::to_owned)
                .ok_or_else(|| GatewayError("Invalid pending start.".into()))
        })
        .collect::<Result<_>>()?;
    let mut matches = Vec::new();
    let mut inconclusive = false;
    for id in run_directories(binding)?.difference(&before) {
        let run = match owned_descriptor(binding, id) {
            Ok(Some(run)) => run,
            Ok(None) if flows_dir(&binding.home).join(id).join("run.json").exists() => continue,
            _ => {
                inconclusive = true;
                continue;
            }
        };
        let operation = match owner_delivery::operation_key(&binding.home, id, &binding.owner) {
            Ok(operation) => operation,
            Err(_) => {
                inconclusive = true;
                continue;
            }
        };
        let matched = if let Some(expected) = pending["operation"].as_str() {
            operation.as_deref() == Some(expected)
        } else if operation.is_none() {
            let mut args = run["inputs"]["args"].clone();
            args.sort_all_objects();
            pending["argsFingerprint"].as_str() == Some(sha256_hex(args.to_string()).as_str())
        } else {
            false
        };
        if matched {
            matches.push(id.clone());
        }
    }
    if pending["operation"].as_str().is_none() && inconclusive {
        return Ok(None);
    }
    if matches.len() != 1 {
        return Ok(None);
    }
    Ok(matches.into_iter().next())
}

fn reconcile(binding: &LiveBinding, pending: &Value) -> Result<Option<Value>> {
    let Some(id) = pending_candidate(binding, pending)? else {
        return Ok(None);
    };
    let result = json!({"runId": id, "status": "reconciled"});
    finish_pending(binding, pending, &result)?;
    Ok(Some(result))
}

pub(super) fn call(
    binding: &LiveBinding,
    name: &str,
    args: &Value,
    native: &mut impl NativePackage,
) -> Result<Value> {
    let obj = args
        .as_object()
        .ok_or_else(|| GatewayError("Invalid tool arguments.".into()))?;
    let operation = obj
        .get("operationId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError("An operationId is required.".into()))?;
    let allowed: &[&str] = match name {
        "start_code_package" => &["operationId", "args"],
        "resume_code_package" => &["operationId", "runId"],
        _ => return fail("Unknown tool."),
    };
    if obj.keys().any(|key| !allowed.contains(&key.as_str())) {
        return fail("Unexpected tool argument.");
    }
    let request = json!({"tool": name, "args": args.get("args"), "runId": args.get("runId")});
    let key = sha256_hex(operation);
    let path = binding.dir.join(format!("operation-{key}.json"));
    if path.exists() {
        let record = read(&path)?;
        if record["request"] != request {
            return fail("Operation ID belongs to a different request.");
        }
        if let Some(result) = record.get("result") {
            let pending_path = binding.dir.join("pending-start.json");
            if pending_path.exists() {
                let pending = read(&pending_path)?;
                if pending["key"] == key && pending["request"] == request {
                    fs::remove_file(pending_path)?;
                }
            }
            return Ok(result.clone());
        }
        let result_path = binding.dir.join(format!("result-{key}.json"));
        return if result_path.exists() {
            read(&result_path)
        } else {
            fail("Operation outcome is unresolved; inspect Flow status.")
        };
    }
    let pending_path = binding.dir.join("pending-start.json");
    if pending_path.exists() {
        let pending = read(&pending_path)?;
        if pending["key"] == key && pending["request"] != request {
            return fail("Operation ID belongs to a different request.");
        }
        let prior_key = pending["key"]
            .as_str()
            .ok_or_else(|| GatewayError("Invalid pending start.".into()))?;
        let prior_path = binding.dir.join(format!("operation-{prior_key}.json"));
        let result = if prior_path.exists() {
            let record = read(&prior_path)?;
            if record["request"] != pending["request"] {
                return fail("Pending start conflicts with its operation record.");
            }
            let result = record
                .get("result")
                .cloned()
                .ok_or_else(|| GatewayError("Start outcome is unresolved.".into()))?;
            fs::remove_file(&pending_path)?;
            Some(result)
        } else {
            reconcile(binding, &pending)?
        };
        if pending["key"] == key && pending["request"] == request {
            return result.ok_or_else(|| {
                GatewayError("Start outcome is unresolved; inspect Flow status.".into())
            });
        }
        if result.is_none() && name == "start_code_package" {
            return fail("A previous start is unresolved; inspect Flow status.");
        }
    }
    if name == "start_code_package" {
        let native_args = args
            .get("args")
            .filter(|v| v.is_object())
            .ok_or_else(|| GatewayError("Start args must be an object.".into()))?;
        let mut canonical = native_args.clone();
        canonical.sort_all_objects();
        let before = run_directories(binding)?;
        let pending = json!({"key": key, "operation": key, "request": request, "argsFingerprint": sha256_hex(canonical.to_string()), "before": before});
        create_pending(&pending_path, &pending)?;
        if let Err(error) = binding.validate() {
            fs::remove_file(&pending_path)?;
            return Err(error);
        }
        let (outcome, unconsumed) = with_package_owner_operation(&binding.owner, &key, || {
            let outcome = native.start(native_args);
            (outcome, owner_delivery::owner_start_pending())
        })?;
        let result = match outcome {
            Ok(result) => result,
            Err(error) if unconsumed => {
                json!({"refused": error.0})
            }
            Err(error) => return Err(error),
        };
        if result.get("refused").is_some() && result.get("runId").is_none() {
            create(&path, &json!({"request": request, "result": result}))?;
            fs::remove_file(&pending_path)?;
            return Ok(result);
        }
        finish_pending(binding, &pending, &result)?;
        Ok(result)
    } else {
        let id = args
            .get("runId")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError("A runId is required.".into()))?;
        owner_delivery::resume_owned(&binding.home, id, &binding.owner, |_| Ok(()))?;
        binding.validate()?;
        create(&path, &json!({"request": request}))?;
        let mut result = owner_delivery::resume_owned(&binding.home, id, &binding.owner, |id| {
            binding.validate()?;
            native.resume(id)
        })?;
        if let Some(object) = result.as_object_mut() {
            object.insert("runId".into(), json!(id));
        } else {
            return fail("Resume outcome is unresolved; inspect Flow status.");
        }
        let result_path = binding.dir.join(format!("result-{key}.json"));
        create(&result_path, &result)?;
        Ok(result)
    }
}

#[cfg(test)]
pub(super) fn registered(binding: &LiveBinding) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let pending_path = binding.dir.join("pending-start.json");
    if let Ok(pending) = read(&pending_path) {
        if let Ok(Some(id)) = pending_candidate(binding, &pending) {
            ids.insert(id);
        }
    }
    for entry in fs::read_dir(&binding.dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("operation-") {
            continue;
        }
        let Ok(record) = read(&entry.path()) else {
            continue;
        };
        if let Some(id) = record["result"]["runId"].as_str() {
            ids.insert(id.to_owned());
        }
        if record["request"]["tool"] == "resume_code_package" {
            if let Some(id) = record["request"]["runId"].as_str() {
                ids.insert(id.to_owned());
            }
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod claude_channel_tests {
    use super::*;

    #[test]
    fn pending_publication_sync_failure_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending-start.json");
        let record = json!({"request": {}});
        assert!(
            create_with_sync(&path, &record, true, |_| Err(std::io::Error::other(
                "sync failed"
            )))
            .is_err()
        );
        assert!(!path.exists());
        create_pending(&path, &record).unwrap();
    }

    struct FailedStart<'a> {
        home: &'a Path,
        refuse: bool,
    }

    #[test]
    fn legacy_receipt_replays_public_operation_id_without_native_start() {
        let home = tempfile::tempdir().unwrap();
        let binding = super::super::provision_original(home.path(), "original").unwrap();
        let public_id = "start:1";
        let args = json!({"operationId": public_id, "args": {}});
        let request = json!({"tool": "start_code_package", "args": {}, "runId": null});
        let result = json!({"runId": "legacy-run", "status": "running"});
        create(
            &binding
                .dir
                .join(format!("operation-{}.json", sha256_hex(public_id))),
            &json!({"request": request, "result": result}),
        )
        .unwrap();
        let mut native = FailedStart {
            home: home.path(),
            refuse: false,
        };
        assert_eq!(
            call(&binding, "start_code_package", &args, &mut native).unwrap(),
            result
        );
        assert!(!flows_dir(home.path()).join("failed-start-fixture").exists());
    }

    impl NativePackage for FailedStart<'_> {
        fn start(&mut self, _: &Value) -> Result<Value> {
            if self.refuse {
                self.refuse = false;
                return fail("Start refused before publication.");
            }
            Journal::create(
                self.home,
                "failed-start-fixture",
                &json!({"workflow":"code-package"}),
            )?;
            fail("Lost start result.")
        }

        fn resume(&mut self, _: &str) -> Result<Value> {
            unreachable!()
        }
    }

    #[test]
    fn failed_start_retires_pending_only_before_publication() {
        let home = tempfile::tempdir().unwrap();
        let binding = super::super::provision_original(home.path(), "original").unwrap();
        let _endpoint = super::super::Endpoint::open(&binding).unwrap();
        let run = flows_dir(home.path()).join("failed-start-fixture");
        let pending = binding.dir.join("pending-start.json");
        let mut native = FailedStart {
            home: home.path(),
            refuse: true,
        };
        let mut start = |operation: &str| {
            call(
                &binding,
                "start_code_package",
                &json!({"operationId": operation, "args": {}}),
                &mut native,
            )
        };

        let refused = start("first").unwrap();
        assert!(refused["refused"].is_string());
        assert!(!pending.exists());
        assert_eq!(start("first").unwrap(), refused);
        assert!(!run.exists());

        assert!(start("second").is_err());
        assert!(run.join("run.json").is_file());
        assert!(pending.is_file());
    }
    #[test]
    fn collision_is_replayed_and_pending_is_retired() {
        let home = tempfile::tempdir().unwrap();
        let binding = super::super::provision_original(home.path(), "original").unwrap();
        let _endpoint = super::super::Endpoint::open(&binding).unwrap();
        let run = flows_dir(home.path()).join("failed-start-fixture");
        fs::create_dir_all(&run).unwrap();
        let mut native = FailedStart {
            home: home.path(),
            refuse: false,
        };
        let args = json!({"operationId": "start:1", "args": {}});
        let first = call(&binding, "start_code_package", &args, &mut native).unwrap();
        assert!(first["refused"].is_string());
        assert!(!binding.dir.join("pending-start.json").exists());
        fs::remove_dir(&run).unwrap();
        assert_eq!(
            call(&binding, "start_code_package", &args, &mut native).unwrap(),
            first
        );
        assert!(!run.exists());
    }

    #[test]
    fn recovery_handles_legacy_and_inconclusive_directories() {
        let home = tempfile::tempdir().unwrap();
        let binding = super::super::provision_original(home.path(), "original").unwrap();
        let args = json!({"example": 1});
        let pending = json!({"before": [], "argsFingerprint": sha256_hex(args.to_string())});
        owner_delivery::with_package_owner(&binding.owner, || {
            Journal::create(
                home.path(),
                "legacy-run",
                &json!({"workflow":"code-package", "inputs":{"args": args}}),
            )
            .unwrap();
        });
        assert_eq!(
            pending_candidate(&binding, &pending).unwrap().as_deref(),
            Some("legacy-run")
        );
        let exact = json!({"before": ["legacy-run"], "operation": "safe"});
        with_package_owner_operation(&binding.owner, "safe", || {
            Journal::create(
                home.path(),
                "exact-run",
                &json!({"workflow":"code-package"}),
            )
            .unwrap();
        })
        .unwrap();
        fs::create_dir_all(flows_dir(home.path()).join("unreadable-run")).unwrap();
        assert_eq!(
            pending_candidate(&binding, &exact).unwrap().as_deref(),
            Some("exact-run")
        );
        assert!(pending_candidate(&binding, &pending).unwrap().is_none());
    }
}
