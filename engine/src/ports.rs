use std::io;

pub type Commit<'a> = Box<dyn FnMut(usize, &[u8]) -> io::Result<()> + 'a>;
pub type Opened<'a> = (Vec<u8>, Commit<'a>);

pub trait Files {
    fn clean_revision(&self) -> Result<String, String> {
        Err("start: cannot verify Git workspace".to_owned())
    }
    fn read(&self, path: &str) -> Result<String, String>;
    fn read_writer(&self, path: &str) -> Result<String, String> {
        self.read(path)
    }
    fn journal(&self) -> io::Result<Opened<'_>>;
    fn project_key(&self) -> &str {
        "local"
    }
    fn model(&self, _key: &str, _request: &str) -> Result<String, String> {
        Err("model: not connected".to_owned())
    }
    /// Opt in to the legacy, unsnapshotted case trial.
    fn legacy_proof(&self) -> bool {
        false
    }
    /// The tree must be pinned to this project and run, with exclusive authority
    /// across preparation, journal commit, staging, checking and restoration,
    /// including provable ownership after interruption.
    fn proof_tree(&self, _run: u64) -> Option<&dyn crate::GateTree> {
        None
    }
    /// Enumerate every staged base case and run only the trusted declared program
    /// with the declared root as `{cases}`. The check must not mutate the tree;
    /// enumeration or authority failures are returned as outer errors.
    fn check_proof(
        &self,
        _run: u64,
        _input: &crate::TrialInput<'_>,
    ) -> Result<(Vec<String>, io::Result<crate::ProcessOutput>), String> {
        Err("not connected".to_owned())
    }
    fn trial(&self, _run: u64, _answer: &str) -> io::Result<Result<(), String>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn gate(
        &self,
        _run: u64,
        _phase: &str,
        _prepared: &str,
        _changes: &[(&str, &str, &str)],
        _cases: &crate::ProposedCases<'_>,
    ) -> Result<String, String> {
        Err("not configured".to_owned())
    }
    fn land(&self, _run: u64, _prepared: &str, _receipt: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn clear_trial(&self, _run: u64) -> io::Result<()> {
        Ok(())
    }
}
