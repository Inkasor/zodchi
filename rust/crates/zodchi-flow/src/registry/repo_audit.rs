use super::Entry;
use zodchi_flow_research::repo_audit;

pub(super) const ENTRY: Entry = Entry {
    dry_run: Some(repo_audit::dry_run),
    ..Entry::new(repo_audit::NAME, "1", repo_audit::start, repo_audit::resume)
};
