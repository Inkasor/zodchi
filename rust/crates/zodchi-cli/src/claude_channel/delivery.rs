use super::{binding::LiveBinding, operations};
use serde_json::{json, Value};
use std::io;
use zodchi_core::util::Result;
use zodchi_flow::journal::owner_delivery::{self, Notice};

pub(super) fn poll(
    binding: &LiveBinding,
    mut output: impl FnMut(&Value, &Notice) -> io::Result<()>,
) -> Result<()> {
    for id in operations::registered(binding)? {
        owner_delivery::dispatch_channel(
            &binding.home,
            &id,
            &binding.owner,
            || binding.validate().is_ok(),
            |notice| {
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
                output(&frame, notice)
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn mark_possible(_: &LiveBinding, _: &Notice) -> io::Result<()> {
    Ok(())
}
