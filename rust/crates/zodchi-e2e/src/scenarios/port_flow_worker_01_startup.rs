use super::{eq, timed, World, SHORT};
use serde_json::json;
use std::io;
use std::path::Path;

pub(super) fn confirms_submitted_worker_entry(
    w: &mut World,
    exe: &Path,
    id: &str,
) -> io::Result<()> {
    let cwd = w.dir.clone();
    let status = timed(w, exe, &cwd, &["status", id], &[], SHORT)?;
    eq(
        w,
        "full status confirms that the submitted worker reached Flow",
        json!([
            status.code,
            status.value["runId"],
            status.value["status"],
            status.value["workerStartup"]
        ]),
        json!([0, id, "running", "running"]),
    )
}
