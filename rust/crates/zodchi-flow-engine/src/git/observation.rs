use super::*;

impl Git {
    /// Every path `git status` lists (both sides of a rename), relative to the repository.
    #[track_caller]
    pub fn dirty(&self) -> Result<Vec<String>> {
        let text = self.run(&["status", "--porcelain=v1", "-z", "-uall"])?;
        let mut out = Vec::new();
        let mut parts = text.split('\0').filter(|s| !s.is_empty());
        while let Some(entry) = parts.next() {
            if entry.len() < 4 {
                continue;
            }
            out.push(entry[3..].to_string());
            if entry.starts_with('R') || entry.starts_with('C') {
                if let Some(from) = parts.next() {
                    out.push(from.to_string());
                }
            }
        }
        Ok(out)
    }

    /// The mode of a path in the user's index ("100755", ...), or None when it is not there.
    #[track_caller]
    pub fn index_mode(&self, path: &str) -> Result<Option<String>> {
        let out = self.run(&["ls-files", "-s", "-z", "--", path])?;
        Ok(out
            .split('\0')
            .find(|e| e.split_once('\t').map(|(_, n)| n) == Some(path))
            .and_then(|e| e.split(' ').next())
            .map(String::from))
    }

    #[track_caller]
    pub fn staged_paths(&self, base: &str, paths: &[String]) -> Result<Vec<String>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let mut args = vec![
            "diff",
            "--cached",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            "--",
        ];
        args.extend(paths.iter().map(String::as_str));
        Ok(self
            .run(&args)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(String::from)
            .collect())
    }

    /// Whether Git keeps the path as a link (mode 120000) in the commit or in the user's index: with core.symlinks
    /// false the work tree holds the link's target as a plain text file, which is no file of the package.
    #[track_caller]
    pub fn tracked_link(&self, commit: &str, path: &str) -> Result<bool> {
        let in_commit = self
            .entry_at(commit, path)?
            .is_some_and(|(mode, _, _)| mode == "120000");
        Ok(in_commit || self.index_mode(path)?.as_deref() == Some("120000"))
    }

    /// The paths that differ between two tree-ishes, with their status letter (A, M, D, T), renames as add and delete.
    #[track_caller]
    pub fn changes(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        self.changes_with_backend(from, to, backend())
    }

    #[track_caller]
    pub(super) fn changes_with_backend(
        &self,
        from: &str,
        to: &str,
        selected: Backend,
    ) -> Result<Vec<(String, String)>> {
        if selected != Backend::Program {
            if let Some(answer) = self.changes_gix(from, to) {
                if selected == Backend::Gix {
                    return Ok(answer);
                }
                return compare_backend("changes", answer, self.changes_program(from, to));
            }
        }
        self.changes_program(from, to)
    }

    // Start with flat, ordinary trees addressed by full object IDs. More complex
    // layouts and change types remain with Git until their ordering is audited.
    pub(super) fn changes_gix(&self, from: &str, to: &str) -> Option<Vec<(String, String)>> {
        if !self.root.join(".git").is_dir()
            || std::env::vars_os().any(|(key, _)| key.to_string_lossy().to_ascii_uppercase().starts_with("GIT_"))
            || [from, to].iter().any(|s| s.len() != 40 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            // Git interprets an existing path matching a revision as ambiguous.
            // Treat inaccessible paths as ambiguous too, including dangling symlinks.
            || [from, to].iter().any(|s| match std::fs::symlink_metadata(self.root.join(s)) {
                Err(error) => error.kind() != std::io::ErrorKind::NotFound,
                Ok(_) => true,
            })
            || self.root.join(".git/objects/info/alternates").exists()
            || self.root.join(".git/shallow").exists()
        {
            return None;
        }
        let repo = gix::discover(&self.root).ok()?;
        if repo.object_hash() != gix::hash::Kind::Sha1 {
            return None;
        }
        if repo.config_snapshot().string("diff.orderFile").is_some() {
            return None;
        }
        if repo
            .references()
            .ok()?
            .prefixed("refs/replace/")
            .ok()?
            .next()
            .is_some()
        {
            return None;
        }
        let old = repo
            .find_object(gix::ObjectId::from_hex(from.as_bytes()).ok()?)
            .ok()?
            .peel_to_tree()
            .ok()?;
        let new = repo
            .find_object(gix::ObjectId::from_hex(to.as_bytes()).ok()?)
            .ok()?
            .peel_to_tree()
            .ok()?;
        let mut changes = Vec::new();
        let mut unsupported = false;
        let mut diff = old.changes().ok()?;
        diff.options(|opts| {
            opts.track_path().track_rewrites(None);
        });
        diff.for_each_to_obtain_tree(&new, |change| {
            use gix::object::tree::diff::Change;
            let (status, path, mode, old_mode) = match change {
                Change::Addition {
                    location,
                    entry_mode,
                    ..
                } => ("A", location, entry_mode, None),
                Change::Deletion {
                    location,
                    entry_mode,
                    ..
                } => ("D", location, entry_mode, None),
                Change::Modification {
                    location,
                    entry_mode,
                    previous_entry_mode,
                    ..
                } => ("M", location, entry_mode, Some(previous_entry_mode)),
                Change::Rewrite { .. } => {
                    unsupported = true;
                    return Ok(std::ops::ControlFlow::Continue(()));
                }
            };
            let bytes: &[u8] = path.as_ref();
            if mode.is_tree()
                || old_mode.is_some_and(|old| {
                    old.kind() != mode.kind() && !(old.is_blob() && mode.is_blob())
                })
                || bytes.contains(&b'/')
                || !bytes.is_ascii()
            {
                unsupported = true;
            }
            changes.push((
                status.to_owned(),
                String::from_utf8_lossy(bytes).into_owned(),
            ));
            Ok(std::ops::ControlFlow::Continue(()))
        })
        .ok()?;
        if unsupported {
            return None;
        }
        changes.sort_by(|a, b| a.1.cmp(&b.1));
        Some(changes)
    }

    #[track_caller]
    pub(super) fn changes_program(&self, from: &str, to: &str) -> Result<Vec<(String, String)>> {
        let out = self.run(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            "--ignore-submodules=none",
            from,
            to,
        ])?;
        let mut parts = out.split('\0').filter(|s| !s.is_empty());
        let mut list = Vec::new();
        while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
            list.push((status.to_string(), path.to_string()));
        }
        Ok(list)
    }
}
