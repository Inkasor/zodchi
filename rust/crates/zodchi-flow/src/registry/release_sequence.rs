use super::{Entry, StatusHooks, NO_STATUS};
use crate::release_sequence as workflow;

pub(super) const ENTRY: Entry = Entry {
    dry_run: Some(workflow::dry_run),
    status: StatusHooks {
        journal_details: Some(workflow::status_with_journal),
        ..NO_STATUS
    },
    finished_approved: Some(|result| result["verdict"] == "passed"),
    ..Entry::new(
        workflow::NAME,
        workflow::VERSION,
        workflow::start,
        workflow::resume,
    )
};
