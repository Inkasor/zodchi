use super::*;

pub(super) struct BoundSnapshotLayout<'a> {
    git: &'a Git,
    top_level: String,
    common: String,
    object_format: String,
    objects: String,
}

impl BoundSnapshotLayout<'_> {
    pub(super) fn top_level(&self) -> &str {
        &self.top_level
    }

    pub(super) fn common_dir(&self) -> PathBuf {
        self.git.common_path(&self.common)
    }

    pub(super) fn object_format(&self) -> &str {
        &self.object_format
    }

    pub(super) fn objects(&self) -> &str {
        &self.objects
    }
}

impl Git {
    pub(super) fn try_bind_snapshot_layout(
        &self,
        selected: Backend,
    ) -> Option<BoundSnapshotLayout<'_>> {
        if selected != Backend::Program {
            return None;
        }
        let out = self
            .output(
                &[
                    "rev-parse",
                    "--show-toplevel",
                    "--git-common-dir",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                    "--show-object-format",
                ],
                &[],
                None,
            )
            .ok()?;
        if !out.status.success() || !out.stderr.is_empty() {
            return None;
        }
        let text = std::str::from_utf8(&out.stdout).ok()?;
        let records: Vec<_> = text.split_inclusive('\n').collect();
        if records.len() != 4
            || records.iter().any(|s| {
                let Some(line) = s.strip_suffix('\n') else {
                    return true;
                };
                let line = line.strip_suffix('\r').unwrap_or(line);
                line.trim().is_empty() || line.starts_with('-') || line.contains(['\r', '\0'])
            })
            || !Path::new(records[0].trim_end_matches(['\r', '\n'])).is_absolute()
            || !Path::new(records[2].trim_end_matches(['\r', '\n'])).is_absolute()
            || !matches!(records[3].trim_end_matches(['\r', '\n']), "sha1" | "sha256")
        {
            return None;
        }
        Some(BoundSnapshotLayout {
            git: self,
            top_level: records[0].into(),
            common: records[1].into(),
            objects: records[2].into(),
            object_format: records[3].into(),
        })
    }

    fn common_path(&self, common: &str) -> PathBuf {
        let common = Path::new(common.trim());
        if common.is_absolute() {
            common.to_path_buf()
        } else {
            self.root.join(common)
        }
    }

    #[track_caller]
    pub fn run(&self, args: &[&str]) -> Result<String> {
        if args == ["rev-parse", "--show-object-format"] {
            return self.object_format_with_backend(backend());
        }
        if args == ["rev-parse", "--show-toplevel"]
            || args
                == [
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ]
        {
            return self.location_with_backend(args, backend());
        }
        // Config reads and remote/fork lookup remain with Git in this rollout;
        // their complete precedence and remote-name semantics need a separate audit.
        self.run_env(args, &[], None)
    }

    #[track_caller]
    pub(super) fn location_with_backend(&self, args: &[&str], selected: Backend) -> Result<String> {
        if selected != Backend::Program {
            if let Some(answer) = self.location_fast(args) {
                if selected == Backend::Gix {
                    return Ok(answer);
                }
                return compare_backend(
                    "repository location",
                    answer,
                    self.run_env(args, &[], None),
                );
            }
        }
        self.run_env(args, &[], None)
    }

    pub(super) fn location_fast(&self, args: &[&str]) -> Option<String> {
        // Git's Windows path spelling and linked/common Git directories need a
        // separate audit. Restrict this fast path to a physical Unix worktree
        // root with a conventional .git directory and ordinary ASCII names.
        #[cfg(unix)]
        if !std::env::vars_os().any(|(key, _)| {
            key.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("GIT_")
        }) && self.root.is_absolute()
            && self.root.join(".git").is_dir()
            && !self.root.join(".git/commondir").exists()
            && std::fs::canonicalize(&self.root)
                .is_ok_and(|path| path.as_os_str() == self.root.as_os_str())
            && self.full_ownership_trust()
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if repo.object_hash() == gix::hash::Kind::Sha1
                    && repo.workdir().is_some_and(|path| path == self.root)
                    && repo.git_dir() == self.root.join(".git")
                {
                    let path = if args == ["rev-parse", "--show-toplevel"] {
                        self.root.clone()
                    } else {
                        self.root.join(".git/objects")
                    };
                    if std::fs::canonicalize(&path).is_ok_and(|canonical| canonical == path) {
                        if let Some(path) = path
                            .to_str()
                            .filter(|path| path.is_ascii() && !path.contains(['\n', '\r']))
                        {
                            let answer = format!("{path}\n");
                            // Older Git versions may echo --path-format instead of
                            // interpreting it. Establish parity with this executable
                            // before using the objects-path result.
                            if args == ["rev-parse", "--show-toplevel"]
                                || self
                                    .run_env(args, &[], None)
                                    .is_ok_and(|output| output == answer)
                            {
                                return Some(answer);
                            }
                        }
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = args;
        None
    }

    pub(super) fn full_ownership_trust(&self) -> bool {
        [self.root.as_path(), self.root.join(".git").as_path()]
            .iter()
            .all(|path| {
                matches!(
                    gix::sec::Trust::from_path_ownership(path),
                    Ok(gix::sec::Trust::Full)
                )
            })
    }

    #[track_caller]
    pub(super) fn object_format_with_backend(&self, selected: Backend) -> Result<String> {
        // Only claim SHA-1 for a conventional worktree with no Git environment
        // overrides. Unsupported formats and repository layouts stay with Git.
        if selected != Backend::Program
            && self.root.join(".git").is_dir()
            && self.full_ownership_trust()
            && !std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("GIT_")
            })
        {
            if let Ok(repo) = gix::discover(&self.root) {
                if repo.workdir().is_some_and(|path| path == self.root)
                    && repo.git_dir() == self.root.join(".git")
                    && repo.object_hash() == gix::hash::Kind::Sha1
                {
                    let answer = "sha1\n".to_owned();
                    if selected == Backend::Gix {
                        return Ok(answer);
                    }
                    return compare_backend(
                        "object format",
                        answer,
                        self.run_env(&["rev-parse", "--show-object-format"], &[], None),
                    );
                }
            }
        }
        self.run_env(&["rev-parse", "--show-object-format"], &[], None)
    }

    /// Refuse linked attributes sources before handing their paths to Git.
    pub(super) fn info_attributes_path(&self) -> Result<PathBuf> {
        // info belongs to the common directory, including for linked worktrees.
        // Do not ask rev-parse for the attributes path: it resolves symlinks.
        let common = self.run(&["rev-parse", "--git-common-dir"])?;
        Ok(self.common_path(&common).join("info").join("attributes"))
    }

    #[doc(hidden)]
    #[track_caller]
    pub fn is_fork(&self) -> Result<bool> {
        self.is_fork_with_backend(backend())
    }

    pub(super) fn is_fork_with_backend(&self, _selected: Backend) -> Result<bool> {
        // Git also reads legacy remotes and untrusted configuration. Until the
        // complete remote-name semantics can be reproduced, use its answer.
        Ok(self
            .run(&["remote"])?
            .lines()
            .any(|name| name == "upstream"))
    }

    pub(crate) fn copy_fork_marker(&self, target: &Git) -> Result<()> {
        if self.is_fork()? {
            // The publish guard reads this name. A URL or refspec would grant the export an actual remote.
            target.run(&[
                "config",
                "--local",
                "remote.upstream.skipDefaultUpdate",
                "true",
            ])?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "layout_tests.rs"]
mod layout_tests;
