//! Owner-scoped native monitor journal access.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Seek,
    time::{Duration, Instant, SystemTime},
};

struct RunCursor {
    offset: u64,
    prefix_hash: sha2::digest::Output<Sha256>,
    events: Vec<Value>,
    stamp: Option<FileStamp>,
    settled: HashSet<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    length: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    identity: (u64, u64),
}

impl FileStamp {
    fn from_metadata(meta: fs::Metadata) -> Result<Self> {
        Ok(Self {
            length: meta.len(),
            modified: meta.modified().map_err(|_| storage())?,
            created: meta.created().ok(),
            identity: file_identity(&meta).ok_or_else(storage)?,
        })
    }
}

fn hash_prefix(file: &mut fs::File, length: u64) -> Result<Sha256> {
    file.rewind().map_err(|_| storage())?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 8192];
    let mut remaining = length;
    while remaining > 0 {
        let size = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..size])
            .map_err(|_| storage())?;
        hash.update(&buffer[..size]);
        remaining -= size as u64;
    }
    Ok(hash)
}

#[cfg(unix)]
fn file_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::windows::fs::MetadataExt;
    Some((meta.creation_time(), 0))
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

type DirectoryStamp = (Option<(u64, u64)>, Option<SystemTime>);

/// Incremental projection of journals belonging to one host conversation.
pub struct Cursor {
    home: PathBuf,
    owner: Owner,
    runs: HashMap<String, RunCursor>,
    pending: VecDeque<String>,
    directory: Option<DirectoryStamp>,
    last_scan: Option<Instant>,
}

impl Cursor {
    pub fn new(home: &Path, owner: Owner) -> Self {
        Self {
            home: home.to_path_buf(),
            owner,
            runs: HashMap::new(),
            pending: VecDeque::new(),
            directory: None,
            last_scan: None,
        }
    }

    pub fn tick(
        &mut self,
        mut authorize: impl FnMut() -> bool,
        mut offer: impl FnMut(&Notice) -> std::io::Result<()>,
    ) -> Result<()> {
        let flows = flows_dir(&self.home);
        let directory_meta = match fs::metadata(&flows) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.directory = None;
                self.last_scan = None;
                self.runs.clear();
                self.pending.clear();
                return Ok(());
            }
            Err(_) => return Err(storage()),
        };
        let stamp = (
            file_identity(&directory_meta),
            directory_meta.modified().ok(),
        );
        let rescan = self.directory != Some(stamp)
            || stamp.0.is_none()
            || stamp.1.is_none()
            || self
                .last_scan
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(60));
        if rescan {
            let mut seen = HashSet::new();
            for entry in fs::read_dir(&flows).map_err(|_| storage())? {
                let entry = entry.map_err(|_| storage())?;
                let name = entry.file_name();
                let Some(id) = name.to_str().filter(|id| is_run_id(id)) else {
                    continue;
                };
                if !entry.file_type().map_err(|_| storage())?.is_dir() {
                    continue;
                }
                seen.insert(id.to_owned());
                if !self.runs.contains_key(id) && !self.pending.iter().any(|item| item == id) {
                    self.pending.push_back(id.to_owned());
                }
            }
            self.runs.retain(|id, _| seen.contains(id));
            self.pending.retain(|id| seen.contains(id));
            // A concurrent directory change forces another scan on the next tick.
            let after = fs::metadata(&flows).map_err(|_| storage())?;
            let after_stamp = (file_identity(&after), after.modified().ok());
            self.directory = if stamp == after_stamp {
                Some(stamp)
            } else {
                None
            };
            self.last_scan = Some(Instant::now());
        }
        // A directory can precede run.json. Retry unresolved descriptors without
        // repeatedly opening every historical descriptor on idle ticks.
        let count = self.pending.len().min(32);
        for _ in 0..count {
            let id = self.pending.pop_front().ok_or_else(storage)?;
            let run_path = flows.join(&id).join("run.json");
            match fs::metadata(&run_path) {
                Ok(_) => {
                    if let Ok((_, run)) = Journal::open(&self.home, &id) {
                        if pinned_owner(&run).as_ref() == Some(&self.owner) {
                            self.runs.insert(
                                id,
                                RunCursor {
                                    offset: 0,
                                    prefix_hash: Sha256::digest([]),
                                    events: Vec::new(),
                                    stamp: None,
                                    settled: HashSet::new(),
                                },
                            );
                        }
                    } else {
                        self.pending.push_back(id);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.pending.push_back(id),
                Err(_) => return Err(storage()),
            }
        }
        let ids: Vec<_> = self.runs.keys().cloned().collect();
        for id in &ids {
            let (journal, run) = Journal::open(&self.home, id).map_err(|_| storage())?;
            if pinned_owner(&run).as_ref() != Some(&self.owner) {
                return Err(storage());
            }
            let path = journal.file("events.jsonl");
            let stamp = FileStamp::from_metadata(fs::metadata(&path).map_err(|_| storage())?)?;
            let cursor = self.runs.get_mut(id).ok_or_else(storage)?;
            if cursor.stamp.is_some_and(|old| {
                stamp.length < old.length
                    || stamp.identity != old.identity
                    || stamp.created != old.created
            }) {
                return Err(GatewayError(
                    "Owner delivery journal was replaced or truncated.".into(),
                ));
            }
            if cursor.stamp != Some(stamp) {
                let mut file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&path)
                    .map_err(|_| storage())?;
                if FileStamp::from_metadata(file.metadata().map_err(|_| storage())?)? != stamp {
                    continue;
                }
                let mut hash = hash_prefix(&mut file, cursor.offset)?;
                if hash.clone().finalize() != cursor.prefix_hash {
                    return Err(GatewayError(
                        "Owner delivery journal was replaced or truncated.".into(),
                    ));
                }
                let suffix_len = stamp.length - cursor.offset;
                let mut bytes = Vec::new();
                (&mut file)
                    .take(suffix_len)
                    .read_to_end(&mut bytes)
                    .map_err(|_| storage())?;
                if bytes.len() as u64 != suffix_len {
                    continue;
                }
                file.sync_all().map_err(|_| storage())?;
                let end = bytes
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |index| index + 1);
                let next_offset = cursor.offset + end as u64;
                hash.update(&bytes[..end]);
                let next_hash = hash.finalize();
                // Recheck the retained prefix together with the new complete records.
                if hash_prefix(&mut file, next_offset)?.finalize() != next_hash {
                    continue;
                }
                if FileStamp::from_metadata(fs::metadata(&path).map_err(|_| storage())?)? != stamp {
                    continue;
                }
                let mut events = Vec::new();
                for line in bytes[..end].split(|byte| *byte == b'\n') {
                    if !line.iter().all(u8::is_ascii_whitespace) {
                        events.push(serde_json::from_slice::<Value>(line).map_err(|_| storage())?);
                    }
                }
                let mut last = cursor
                    .events
                    .last()
                    .and_then(|event| event.get("seq"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                for event in &events {
                    let seq = event
                        .get("seq")
                        .and_then(Value::as_u64)
                        .filter(|seq| *seq > last)
                        .ok_or_else(storage)?;
                    if event.get("kind").and_then(Value::as_str).is_none() {
                        return Err(storage());
                    }
                    last = seq;
                }
                let old_len = cursor.events.len();
                cursor.events.extend(events);
                if let Err(error) = crate::external_wait::checked_checkpoint(&cursor.events) {
                    cursor.events.truncate(old_len);
                    return Err(error);
                }
                cursor.prefix_hash = next_hash;
                cursor.offset = next_offset;
                cursor.stamp = Some(stamp);
            }
            let result = if journal
                .file("result.json")
                .try_exists()
                .map_err(|_| storage())?
            {
                Some(journal.read_value("result.json").ok_or_else(storage)?)
            } else {
                None
            };
            let finished = finished_event(&cursor.events, result.as_ref());
            for event in &cursor.events {
                let seq = event["seq"].as_u64().ok_or_else(storage)?;
                if cursor.settled.contains(&seq) {
                    continue;
                }
                let (kind, text) = match event["kind"].as_str() {
                    Some("waiting") => (NoticeKind::Question, field(event, "question")),
                    Some("stop") => (
                        NoticeKind::Stop,
                        field(event, "stoppedAt").or_else(|| field(event, "step")),
                    ),
                    Some("finished") if finished.is_some_and(|item| std::ptr::eq(item, event)) => (
                        NoticeKind::Completion,
                        result
                            .as_ref()
                            .and_then(|v| field(v, "verdict"))
                            .or_else(|| field(event, "verdict"))
                            .or_else(|| {
                                result
                                    .as_ref()
                                    .and_then(|v| field(v, "status"))
                                    .or_else(|| field(event, "status"))
                            }),
                    ),
                    _ => continue,
                };
                let _local = DELIVERY_LOCK.lock().map_err(|_| storage())?;
                let _lock = Journal::lock_directory(journal.file("owner-delivery-lock"))
                    .map_err(|_| storage())?;
                let (_, current_run) = Journal::open(&self.home, id).map_err(|_| storage())?;
                if pinned_owner(&current_run).as_ref() != Some(&self.owner) {
                    return Err(storage());
                }
                let pending = format!("owner-delivery-{seq}-pending.json");
                let delivered = format!("owner-delivery-{seq}-delivered.json");
                let prepared = format!("owner-delivery-{seq}-prepared.json");
                let uncertain = format!("owner-delivery-{seq}-possibly-written.json");
                let has_pending = receipt(&journal, &pending, seq)?;
                let has_delivered = receipt(&journal, &delivered, seq)?;
                let has_prepared = receipt(&journal, &prepared, seq)?;
                let has_uncertain = receipt(&journal, &uncertain, seq)?;
                if has_delivered || has_uncertain || (has_pending && !has_prepared) {
                    cursor.settled.insert(seq);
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
                    sync_receipt_directory(&journal)?;
                }
                if !has_pending {
                    journal
                        .write_value(&pending, &marker)
                        .map_err(|_| storage())?;
                    sync_receipt_directory(&journal)?;
                }
                journal
                    .write_value(&uncertain, &marker)
                    .map_err(|_| storage())?;
                sync_receipt_directory(&journal)?;
                let notice = Notice {
                    run_id: id.clone(),
                    seq,
                    kind,
                    text,
                };
                cursor.settled.insert(seq);
                offer(&notice).map_err(|e| GatewayError(format!("Monitor output failed: {e}")))?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn sync_receipt_directory(journal: &Journal) -> Result<()> {
    let path = journal.file("owner-delivery-sync");
    let parent = path.parent().ok_or_else(storage)?;
    fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| storage())
}

#[cfg(not(unix))]
fn sync_receipt_directory(_: &Journal) -> Result<()> {
    Ok(())
}
