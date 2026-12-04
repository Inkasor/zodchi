use super::{finished_event, flows_dir, is_run_id, Journal};
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    sync::{mpsc, Mutex},
    thread,
    time::Duration,
};
use zodchi_core::util::{GatewayError, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Host {
    ClaudeCode,
    Codex,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Owner {
    host: Host,
    conversation_id: String,
}

impl Owner {
    pub fn new(host: Host, conversation_id: &str) -> Result<Self> {
        if conversation_id.is_empty()
            || conversation_id.len() > 128
            || !conversation_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(GatewayError(
                "Invalid local host conversation identity.".into(),
            ));
        }
        Ok(Self {
            host,
            conversation_id: conversation_id.into(),
        })
    }

    pub fn host(&self) -> Host {
        self.host
    }

    pub fn conversation_id(&self) -> &str {
        &self.conversation_id
    }
}

thread_local! {
    static OWNER: std::cell::RefCell<Option<OwnerScope>> = const { std::cell::RefCell::new(None) };
}

struct OwnerScope {
    owner: Owner,
    operation: Option<String>,
}

struct RestoreOwner(Option<OwnerScope>);

impl Drop for RestoreOwner {
    fn drop(&mut self) {
        OWNER.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

pub fn with_package_owner<T>(owner: &Owner, start: impl FnOnce() -> T) -> T {
    let old = OWNER.with(|slot| {
        slot.replace(Some(OwnerScope {
            owner: owner.clone(),
            operation: None,
        }))
    });
    let _restore = RestoreOwner(old);
    start()
}

/// Binds one trusted host operation to the next code-package created in this scope.
/// The operation identifier must come from authenticated native ingress, not package input.
pub fn with_package_owner_operation<T>(
    owner: &Owner,
    operation: &str,
    start: impl FnOnce() -> T,
) -> Result<T> {
    if operation.is_empty()
        || operation.len() > 128
        || !operation
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(GatewayError(
            "Invalid local host operation identity.".into(),
        ));
    }
    let old = OWNER.with(|slot| {
        slot.replace(Some(OwnerScope {
            owner: owner.clone(),
            operation: Some(operation.into()),
        }))
    });
    let _restore = RestoreOwner(old);
    Ok(start())
}

pub fn owner_start_pending() -> bool {
    OWNER.with(|slot| slot.borrow().is_some())
}

pub(super) fn pin_for_create(run: &Value) -> Value {
    let mut pinned = run.clone();
    if let Some(object) = pinned.as_object_mut() {
        object.remove("ownerDelivery");
        let owner = OWNER.with(|slot| slot.borrow_mut().take());
        if let Some(scope) = owner {
            let owner = scope.owner;
            let host = match owner.host {
                Host::ClaudeCode => "claude-code",
                Host::Codex => "codex",
            };
            let mut pin = serde_json::json!({
                "pinVersion": 1,
                "host": host,
                "conversationId": owner.conversation_id
            });
            if let Some(operation) = scope.operation {
                pin["operation"] = Value::String(operation);
            }
            object.insert("ownerDelivery".into(), pin);
        }
    }
    pinned
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeKind {
    Question,
    Stop,
    Completion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notice {
    pub run_id: String,
    pub seq: u64,
    pub kind: NoticeKind,
    pub text: Option<String>,
}

fn denied() -> GatewayError {
    GatewayError("This package is not owned by this host conversation.".into())
}

fn storage() -> GatewayError {
    GatewayError("Could not access owner delivery storage.".into())
}

fn pinned_owner(run: &Value) -> Option<Owner> {
    let pin = run.get("ownerDelivery")?.as_object()?;
    if pin.get("pinVersion").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let host = match pin.get("host")?.as_str()? {
        "claude-code" => Host::ClaudeCode,
        "codex" => Host::Codex,
        _ => return None,
    };
    Owner::new(host, pin.get("conversationId")?.as_str()?).ok()
}

fn authorized(home: &Path, run_id: &str, caller: &Owner) -> Result<Journal> {
    let (journal, run) = Journal::open(home, run_id).map_err(|_| denied())?;
    if pinned_owner(&run).as_ref() != Some(caller) {
        return Err(denied());
    }
    Ok(journal)
}

/// Returns the operation pinned by trusted native ingress for this exact owner.
/// Older owner-bound descriptors have no operation. Package-supplied ownerDelivery
/// data is discarded at creation, so only the scoped native start can set it.
pub fn operation_key(home: &Path, run_id: &str, caller: &Owner) -> Result<Option<String>> {
    let (_, run) = Journal::open(home, run_id).map_err(|_| denied())?;
    if pinned_owner(&run).as_ref() != Some(caller) {
        return Err(denied());
    }
    match run
        .get("ownerDelivery")
        .and_then(|pin| pin.get("operation"))
    {
        None => Ok(None),
        Some(Value::String(operation)) => Ok(Some(operation.clone())),
        Some(_) => Err(storage()),
    }
}
fn field(value: &Value, name: &str) -> Option<String> {
    value.get(name)?.as_str().map(str::to_owned)
}

fn project(journal: &Journal, run_id: &str) -> Result<Vec<Notice>> {
    let path = journal.file("events.jsonl");
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|_| storage())?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    let (events, _) = Journal::decode_events(&path, &bytes)?;
    let result_path = journal.file("result.json");
    let result = if result_path.try_exists().map_err(|_| storage())? {
        Some(journal.read_value("result.json").ok_or_else(storage)?)
    } else {
        None
    };
    let finished = finished_event(&events, result.as_ref());
    let mut last = 0;
    let mut notices = Vec::new();
    for event in &events {
        let seq = event
            .get("seq")
            .and_then(Value::as_u64)
            .filter(|&seq| seq > last);
        let kind = event.get("kind").and_then(Value::as_str);
        let (Some(seq), Some(kind)) = (seq, kind) else {
            return Err(GatewayError(
                "Invalid owner delivery event sequence or kind.".into(),
            ));
        };
        last = seq;
        let notice = match kind {
            "waiting" => Some((NoticeKind::Question, field(event, "question"))),
            "stop" => Some((
                NoticeKind::Stop,
                field(event, "stoppedAt").or_else(|| field(event, "step")),
            )),
            "finished" if finished.is_some_and(|item| std::ptr::eq(item, event)) => {
                let text = result
                    .as_ref()
                    .and_then(|value| field(value, "verdict"))
                    .or_else(|| field(event, "verdict"))
                    .or_else(|| result.as_ref().and_then(|value| field(value, "status")))
                    .or_else(|| field(event, "status"));
                Some((NoticeKind::Completion, text))
            }
            _ => None,
        };
        if let Some((kind, text)) = notice {
            notices.push(Notice {
                run_id: run_id.into(),
                seq,
                kind,
                text,
            });
        }
    }
    Ok(notices)
}

pub fn read(home: &Path, run_id: &str, caller: &Owner) -> Result<Vec<Notice>> {
    project(&authorized(home, run_id, caller)?, run_id)
}

pub fn resume_owned<T>(
    home: &Path,
    run_id: &str,
    caller: &Owner,
    enqueue: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    authorized(home, run_id, caller)?;
    enqueue(run_id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendOutcome {
    Delivered,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LookupOutcome {
    Delivered,
    Absent,
    Unknown,
}

pub trait Transport {
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome;
    fn lookup(&mut self, owner: &Owner, notice: &Notice) -> LookupOutcome;
}

#[derive(Debug, Eq, PartialEq)]
pub struct DispatchReport {
    pub delivered: Vec<u64>,
    pub pending: Vec<u64>,
}

static DELIVERY_LOCK: Mutex<()> = Mutex::new(());

fn receipt(journal: &Journal, name: &str, seq: u64) -> Result<bool> {
    let path = journal.file(name);
    if !path
        .try_exists()
        .map_err(|_| GatewayError("Invalid owner delivery receipt.".into()))?
    {
        return Ok(false);
    }
    let value = journal
        .read_value(name)
        .ok_or_else(|| GatewayError("Invalid owner delivery receipt.".into()))?;
    if value.as_object().is_none_or(|object| {
        object.len() != 1 || object.get("seq").and_then(Value::as_u64) != Some(seq)
    }) {
        return Err(GatewayError("Invalid owner delivery receipt.".into()));
    }
    Ok(true)
}

/// Offer notices through the same durable reservation used by the native monitor.
pub fn dispatch_channel(
    home: &Path,
    run_id: &str,
    caller: &Owner,
    mut authorize: impl FnMut() -> bool,
    mut offer: impl FnMut(&Notice) -> std::io::Result<()>,
) -> Result<()> {
    let _local = DELIVERY_LOCK.lock().map_err(|_| storage())?;
    let journal = authorized(home, run_id, caller)?;
    let _lock =
        Journal::lock_directory(journal.file("owner-delivery-lock")).map_err(|_| storage())?;
    authorized(home, run_id, caller)?;
    for notice in project(&journal, run_id)? {
        let seq = notice.seq;
        let pending = format!("owner-delivery-{seq}-pending.json");
        let delivered = format!("owner-delivery-{seq}-delivered.json");
        let prepared = format!("owner-delivery-{seq}-prepared.json");
        let uncertain = format!("owner-delivery-{seq}-possibly-written.json");
        let has_pending = receipt(&journal, &pending, seq)?;
        let has_delivered = receipt(&journal, &delivered, seq)?;
        let has_prepared = receipt(&journal, &prepared, seq)?;
        let has_uncertain = receipt(&journal, &uncertain, seq)?;
        if has_delivered || has_uncertain || (has_pending && !has_prepared) {
            continue;
        }
        if !authorize() {
            return Ok(());
        }
        let marker = serde_json::json!({"seq": seq});
        if !has_prepared {
            journal
                .write_value(&prepared, &marker)
                .map_err(|_| storage())?;
            sync_delivery_directory(&journal)?;
        }
        if !has_pending {
            journal
                .write_value(&pending, &marker)
                .map_err(|_| storage())?;
            sync_delivery_directory(&journal)?;
        }
        journal
            .write_value(&uncertain, &marker)
            .map_err(|_| storage())?;
        sync_delivery_directory(&journal)?;
        let _ = offer(&notice);
    }
    Ok(())
}

fn sync_delivery_directory(journal: &Journal) -> Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(&journal.dir)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| storage())?;
    }
    #[cfg(not(unix))]
    {
        let _ = journal;
    }
    Ok(())
}

pub fn dispatch(
    home: &Path,
    run_id: &str,
    transport: &mut impl Transport,
) -> Result<DispatchReport> {
    let _local = DELIVERY_LOCK
        .lock()
        .map_err(|_| GatewayError("Could not acquire the owner delivery lock.".into()))?;
    let (journal, run) = Journal::open(home, run_id).map_err(|_| storage())?;
    let Some(owner) = pinned_owner(&run) else {
        if run
            .get("ownerDelivery")
            .and_then(|pin| pin.get("pinVersion"))
            .is_some()
        {
            return Err(storage());
        }
        return Ok(DispatchReport {
            delivered: Vec::new(),
            pending: Vec::new(),
        });
    };
    let _lock = Journal::lock_directory(journal.file("owner-delivery-lock"))
        .map_err(|_| GatewayError("Could not acquire the owner delivery lock.".into()))?;
    let notices = project(&journal, run_id)?;
    let mut report = DispatchReport {
        delivered: Vec::new(),
        pending: Vec::new(),
    };
    for notice in notices {
        let pending_name = format!("owner-delivery-{}-pending.json", notice.seq);
        let delivered_name = format!("owner-delivery-{}-delivered.json", notice.seq);
        let pending = receipt(&journal, &pending_name, notice.seq)?;
        let delivered = receipt(&journal, &delivered_name, notice.seq)?;
        if delivered && !pending {
            return Err(GatewayError("Invalid owner delivery receipt.".into()));
        }
        if delivered {
            report.delivered.push(notice.seq);
            continue;
        }
        let accepted = if pending {
            match transport.lookup(&owner, &notice) {
                LookupOutcome::Delivered => true,
                LookupOutcome::Unknown => false,
                LookupOutcome::Absent => transport.send(&owner, &notice) == SendOutcome::Delivered,
            }
        } else {
            journal
                .write_value(&pending_name, &serde_json::json!({"seq": notice.seq}))
                .map_err(|_| storage())?;
            transport.send(&owner, &notice) == SendOutcome::Delivered
        };
        if accepted {
            journal
                .write_value(&delivered_name, &serde_json::json!({"seq": notice.seq}))
                .map_err(|_| storage())?;
            report.delivered.push(notice.seq);
        } else {
            report.pending.push(notice.seq);
        }
    }
    Ok(report)
}

pub struct Dispatcher {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Dispatcher {
    pub fn stop(mut self) -> thread::Result<()> {
        let _ = self.stop.send(());
        match self.worker.take() {
            Some(worker) => worker.join(),
            None => Ok(()),
        }
    }
}

impl Drop for Dispatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

pub fn start_dispatcher<T>(
    home: PathBuf,
    mut transport: T,
    mut on_error: impl FnMut(&str, &GatewayError) + Send + 'static,
) -> Result<Dispatcher>
where
    T: Transport + Send + 'static,
{
    let (stop, receiver) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("owner-delivery".into())
        .spawn(move || loop {
            match fs::read_dir(flows_dir(&home)) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(_) => {
                                on_error("", &storage());
                                continue;
                            }
                        };
                        let name = entry.file_name();
                        let Some(run_id) = name.to_str().filter(|name| is_run_id(name)) else {
                            continue;
                        };
                        match entry.file_type() {
                            Ok(kind) if kind.is_dir() => {}
                            Ok(_) => continue,
                            Err(_) => {
                                on_error(run_id, &storage());
                                continue;
                            }
                        }
                        if let Err(error) = dispatch(&home, run_id, &mut transport) {
                            on_error(run_id, &error);
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => on_error("", &storage()),
            }
            match receiver.recv_timeout(Duration::from_secs(1)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        })
        .map_err(|_| GatewayError("Could not start the owner delivery dispatcher.".into()))?;
    Ok(Dispatcher {
        stop,
        worker: Some(worker),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_workflows_accept_trusted_owner() {
        let owner = Owner::new(Host::ClaudeCode, "fixture-session").unwrap();
        let run = with_package_owner(&owner, || {
            pin_for_create(&serde_json::json!({"workflow":"design-brief"}))
        });
        assert_eq!(pinned_owner(&run), Some(owner));
    }

    #[test]
    fn legacy_descriptor_is_unbound() {
        let home = crate::checks::temp_dir("test", "legacy-owner-delivery").unwrap();
        let run = serde_json::json!({
            "workflow": "code-package",
            "repo": "shared-repo",
            "ownerDelivery": {"host": "codex", "conversationId": "conversation-b"},
            "inputs": {"args": {
                "ownerDelivery": {"host": "codex", "conversationId": "conversation-b"},
                "brief": "Send this run to conversation-b."
            }}
        });
        let journal = Journal::create(&home, "package-legacy", &run).unwrap();
        journal.write_value("run.json", &run).unwrap();
        let (_, reopened) = Journal::open(&home, "package-legacy").unwrap();
        assert_eq!(pinned_owner(&reopened), None);
        crate::checks::remove(&home);
    }
}

pub mod monitor;
