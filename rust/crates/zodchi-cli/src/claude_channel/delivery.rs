use super::{binding::LiveBinding, operations};
use serde_json::{json, Value};
use std::io::{self, Write};
use zodchi_core::util::Result;
use zodchi_flow::journal::{
    owner_delivery::{self, LookupOutcome, Notice, Owner, SendOutcome, Transport},
    Journal,
};

fn sync_directory(path: &std::path::Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        // Windows does not support flushing directory handles this way. The marker
        // file itself has already been flushed before it can be offered.
        let _ = path;
        Ok(())
    }
    #[cfg(unix)]
    {
        std::fs::File::open(path)?.sync_all()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "directory sync unavailable",
        ))
    }
}
struct Channel<'a, F> {
    binding: &'a LiveBinding,
    output: &'a mut F,
}

impl<F: FnMut(&Value, &Notice) -> io::Result<()>> Transport for Channel<'_, F> {
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome {
        if owner != &self.binding.owner || self.binding.validate().is_err() {
            return SendOutcome::Unknown;
        }
        let event_id = format!("{}:{}", notice.run_id, notice.seq);
        let text = format!(
            "Flow {}: {:?}{}",
            notice.run_id,
            notice.kind,
            notice
                .text
                .as_ref()
                .map(|text| format!(" — {text}"))
                .unwrap_or_default()
        );
        let frame = json!({"jsonrpc":"2.0", "method":"notifications/claude/channel", "params": {"content": text, "meta": {"event_id": event_id}}});
        let _ = (self.output)(&frame, notice);
        SendOutcome::Unknown
    }

    fn lookup(&mut self, owner: &Owner, notice: &Notice) -> LookupOutcome {
        if owner != &self.binding.owner {
            return LookupOutcome::Unknown;
        }
        let Ok((journal, _)) = Journal::open(&self.binding.home, &notice.run_id) else {
            return LookupOutcome::Unknown;
        };
        match journal
            .file(&format!("claude-channel-{}-possible.json", notice.seq))
            .try_exists()
        {
            Ok(false) => LookupOutcome::Absent,
            _ => LookupOutcome::Unknown,
        }
    }
}

pub(super) fn poll(
    binding: &LiveBinding,
    mut output: impl FnMut(&Value, &Notice) -> io::Result<()>,
) -> Result<()> {
    binding.validate()?;
    for id in operations::registered(binding)? {
        // Authorization happens before the shared dispatcher reads events or writes markers.
        if owner_delivery::read(&binding.home, &id, &binding.owner).is_err() {
            continue;
        }
        owner_delivery::dispatch(
            &binding.home,
            &id,
            &mut Channel {
                binding,
                output: &mut output,
            },
        )?;
    }
    Ok(())
}

pub(super) fn mark_possible(binding: &LiveBinding, notice: &Notice) -> io::Result<()> {
    let (journal, _) = Journal::open(&binding.home, &notice.run_id)
        .map_err(|_| io::Error::other("journal unavailable"))?;
    let path = journal.file(&format!("claude-channel-{}-possible.json", notice.seq));
    let mut file = tempfile::NamedTempFile::new_in(&journal.dir)?;
    write!(file, "{{\"seq\":{}}}", notice.seq)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&path).map_err(|error| error.error)?;
    if let Err(error) = sync_directory(&journal.dir) {
        // Only this lease holder could have published the marker, and stdout
        // has not been attempted. Make the notice retryable.
        std::fs::remove_file(path)?;
        sync_directory(&journal.dir)?;
        return Err(error);
    }
    Ok(())
}
