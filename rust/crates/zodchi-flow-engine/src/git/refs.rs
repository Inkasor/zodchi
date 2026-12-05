use super::*;

impl Git {
    // A failure or a non-empty result always disables batching, just as the
    // program probe does. Restrict discovery until other layouts are audited.
    #[track_caller]
    pub(super) fn no_replacements(&self, selected: Backend) -> bool {
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if let Ok(refs) = repo.references() {
                    if let Ok(mut iter) = refs.prefixed("refs/replace/") {
                        // A malformed ref is delegated to Git. A valid ref, or an
                        // empty iterator, has a directly comparable answer.
                        let gix_answer = match iter.next() {
                            None => Some(true),
                            Some(Ok(_)) => Some(false),
                            Some(Err(_)) => None,
                        };
                        if let Some(gix_answer) = gix_answer {
                            if selected == Backend::Gix {
                                return gix_answer;
                            }
                            let answer = self.no_replacements_program();
                            assert_eq!(answer, gix_answer, "replacement probe backend mismatch: program={answer:?}, gix={gix_answer:?}");
                            return answer;
                        }
                    }
                }
            }
        }
        self.no_replacements_program()
    }

    #[track_caller]
    pub(super) fn no_replacements_program(&self) -> bool {
        self.output(
            &["for-each-ref", "--format=%(refname)", "refs/replace/"],
            &[],
            None,
        )
        .is_ok_and(|out| out.status.success() && out.stdout.is_empty())
    }

    #[track_caller]
    pub fn rev(&self, what: &str) -> Result<String> {
        // cat-file keeps its index in memory; index expressions must be resolved by a fresh process.
        if !what.contains(':') && !what.chars().any(char::is_whitespace) {
            if let Some((id, _, _, _)) = self.batch(what, false) {
                return Ok(id);
            }
        }
        self.rev_once(what)
    }

    #[track_caller]
    pub(crate) fn rev_once(&self, what: &str) -> Result<String> {
        Ok(self
            .run(&["rev-parse", "--verify", "--quiet", "--end-of-options", what])?
            .trim()
            .to_string())
    }

    /// The branch HEAD names, or None when HEAD is detached.
    #[track_caller]
    pub fn branch(&self) -> Result<Option<String>> {
        self.branch_with_backend(backend())
    }

    #[track_caller]
    pub(super) fn branch_with_backend(&self, selected: Backend) -> Result<Option<String>> {
        // Restrict this first implementation to ordinary worktrees. Git environment
        // overrides and linked worktrees are left to the program adapter.
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if let Ok(name) = repo.head_name() {
                    let answer = name.map(|n| {
                        String::from_utf8_lossy(n.as_bstr().as_ref())
                            .trim()
                            .to_owned()
                    });
                    if selected == Backend::Gix {
                        return Ok(answer);
                    }
                    return compare_backend("branch", answer, self.branch_program());
                }
            }
        }
        self.branch_program()
    }

    #[track_caller]
    pub(super) fn branch_program(&self) -> Result<Option<String>> {
        let out = self.output(&["symbolic-ref", "-q", "HEAD"], &[], None)?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if out.status.success() && !name.is_empty() {
            Some(name)
        } else {
            None
        })
    }
}
