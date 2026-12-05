use zodchi_flow::journal::owner_delivery::{Notice, NoticeKind};

pub(super) fn line(notice: &Notice) -> Vec<u8> {
    let kind = match notice.kind {
        NoticeKind::Question => "question",
        NoticeKind::Stop => "stopped",
        NoticeKind::Completion => "completed",
    };
    let mut preview: String = notice
        .text
        .as_deref()
        .unwrap_or("")
        .chars()
        .take(512)
        .collect();
    loop {
        let value = serde_json::json!({"event_id": format!("{}:{}", notice.run_id, notice.seq), "kind": kind, "text": preview});
        let mut bytes =
            serde_json::to_vec(&value).expect("serializing a monitor notice cannot fail");
        if bytes.len() < 1024 {
            bytes.push(b'\n');
            return bytes;
        }
        if preview.pop().is_none() {
            return Vec::new();
        }
    }
}
