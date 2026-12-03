use super::*;

impl Git {
    #[track_caller]
    pub fn reset_index_paths(&self, base: &str, paths: &[String]) -> Result<()> {
        if !paths.is_empty() {
            let mut args = vec!["reset", "-q", "--no-refresh", base, "--"];
            args.extend(paths.iter().map(String::as_str));
            self.run(&args)?;
        }
        Ok(())
    }

    /// Overlay exact candidate entries on the target tree through an alternate index.
    #[doc(hidden)]
    #[track_caller]
    pub fn overlay_tree(
        &self,
        parent: &str,
        candidate: &str,
        paths: &[String],
        scratch: &Path,
    ) -> Result<String> {
        let mut entries = String::new();
        let zero = "0".repeat(parent.len());
        for path in paths {
            match self.entry_at(candidate, path)? {
                Some((mode, kind, blob))
                    if kind == "blob" && matches!(mode.as_str(), "100644" | "100755") =>
                {
                    entries.push_str(&format!("{mode} {blob}\t{path}\0"));
                }
                None => entries.push_str(&format!("0 {zero}\t{path}\0")),
                Some(_) => return fail(format!("Application requires a regular file at {path}.")),
            }
        }
        std::fs::create_dir_all(scratch)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
        let tree = self
            .run_env(&["read-tree", parent], &env, None)
            .and_then(|_| {
                self.run_env(
                    &["update-index", "-z", "--index-info"],
                    &env,
                    Some(entries.as_bytes()),
                )
            })
            .and_then(|_| self.run_env(&["write-tree"], &env, None));
        let _ = std::fs::remove_file(index);
        let tree = tree?.trim().to_owned();
        let mut changed: Vec<_> = self
            .changes(parent, &tree)?
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        changed.sort();
        let mut expected = paths.to_vec();
        expected.sort();
        if changed != expected {
            return fail("The combined tree does not change exactly the candidate's paths.");
        }
        Ok(tree)
    }

    /// The pinned candidate is an unsigned, single-parent commit. Copy its metadata and message byte for byte.
    #[doc(hidden)]
    #[track_caller]
    pub fn copy_commit(
        &self,
        candidate: &str,
        base: &str,
        candidate_tree: &str,
        parent: &str,
        tree: &str,
    ) -> Result<String> {
        let original = self.output(&["cat-file", "commit", candidate], &[], None)?;
        let prefix = format!("tree {candidate_tree}\nparent {base}\n");
        let Some(metadata) = original
            .stdout
            .strip_prefix(prefix.as_bytes())
            .filter(|_| original.status.success())
        else {
            return fail("The approved candidate commit could not be read with its original tree and parent.");
        };
        if !metadata.starts_with(b"author ") {
            return fail("The approved candidate is missing its author or has another parent.");
        }
        let mut bytes = format!("tree {tree}\nparent {parent}\n").into_bytes();
        bytes.extend_from_slice(metadata);
        Ok(self
            .run_env(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                &[],
                Some(&bytes),
            )?
            .trim()
            .to_owned())
    }

    /// The tree of `parent` with the claimed paths taken from the work tree as `git add -A` takes them (deleted ones
    /// removed), written through an index of its own; the paths of `exec` keep their executable mode (a renamed
    /// script). The user's index and work tree stay as they are. A tree that differs from the parent anywhere but at
    /// the claimed paths themselves is refused.
    #[track_caller]
    pub fn candidate_tree(
        &self,
        parent: &str,
        paths: &[String],
        exec: &[String],
        scratch: &Path,
    ) -> Result<String> {
        self.candidate_tree_with_modes(parent, paths, exec, &[], scratch)
    }

    /// Build a candidate with explicit executable removals for repair postimages.
    pub fn candidate_tree_exact(
        &self,
        parent: &str,
        paths: &[String],
        exec: &[String],
        non_exec: &[String],
        scratch: &Path,
    ) -> Result<String> {
        self.candidate_tree_with_modes(parent, paths, exec, non_exec, scratch)
    }

    fn candidate_tree_with_modes(
        &self,
        parent: &str,
        paths: &[String],
        exec: &[String],
        non_exec: &[String],
        scratch: &Path,
    ) -> Result<String> {
        let (setting, _) = self.validated_attributes_sources()?;
        std::fs::create_dir_all(scratch)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
        self.run_env(&["read-tree", parent], &env, None)?;
        // A path that is neither in the work tree nor in the parent has nothing to add (git would refuse it).
        let mut present = Vec::new();
        for p in paths {
            if self.root.join(p).exists() || self.exists_at(parent, p)? {
                present.push(p.as_str());
            }
        }
        let configured = self.attributes_file_using(setting.as_deref())?;
        let attributes = format!("core.attributesFile={configured}");
        let mut args = vec!["-c", attributes.as_str(), "add", "-A", "-f", "--"];
        args.extend(present.iter().copied());
        let added = if present.is_empty() {
            Ok(String::new())
        } else {
            self.run_env(&args, &env, None)
        };
        let mut chmod = vec!["update-index", "--chmod=+x", "--"];
        chmod.extend(
            exec.iter()
                .filter(|p| paths.contains(p) && self.root.join(p).is_file())
                .map(String::as_str),
        );
        let moded = added.and_then(|_| {
            if chmod.len() > 3 {
                self.run_env(&chmod, &env, None)
            } else {
                Ok(String::new())
            }
        });
        let mut unchmod = vec!["update-index", "--chmod=-x", "--"];
        unchmod.extend(
            non_exec
                .iter()
                .filter(|p| paths.contains(p) && self.root.join(p).is_file())
                .map(String::as_str),
        );
        let moded = moded.and_then(|_| {
            if unchmod.len() > 3 {
                self.run_env(&unchmod, &env, None)
            } else {
                Ok(String::new())
            }
        });
        let tree = moded.and_then(|_| self.run_env(&["write-tree"], &env, None));
        let _ = std::fs::remove_file(&index);
        let tree = tree?.trim().to_string();
        // Claims compare without case, as the claim files keep them.
        let stray: Vec<String> = self
            .changes(parent, &tree)?
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| !paths.iter().any(|c| c.to_lowercase() == p.to_lowercase()))
            .collect();
        if !stray.is_empty() {
            return fail(format!(
                "the candidate tree changes paths that are not claimed files: {}",
                stray.join(", ")
            ));
        }
        Ok(tree)
    }
}
