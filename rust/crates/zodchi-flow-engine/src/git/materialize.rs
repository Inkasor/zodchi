use super::layout::BoundSnapshotLayout;
use super::*;

pub(super) fn reuse_settings() -> bool {
    std::env::var("ZODCHI_GIT_CACHE").as_deref() != Ok("0")
}

impl Git {
    /// Writes the files of `tree` into `dir` (which must not exist yet), through an index of its own.
    #[track_caller]
    pub fn export(&self, tree: &str, dir: &Path, scratch: &Path) -> Result<()> {
        self.export_paths(tree, dir, scratch, None)
    }

    #[track_caller]
    pub fn export_paths(
        &self,
        tree: &str,
        dir: &Path,
        scratch: &Path,
        paths: Option<&[String]>,
    ) -> Result<()> {
        let (setting, _) = self.validated_attributes_sources()?;
        std::fs::create_dir_all(dir)?;
        let index = scratch.join(format!("index-{}", rand::random::<u32>()));
        // Attribute lookup must use the exported tree's index, not the source worktree.
        // In the empty export worktree Git falls back to the index for .gitattributes,
        // even when only a subset of paths is checked out.
        let worktree = std::fs::canonicalize(dir)?;
        let env = [
            ("GIT_INDEX_FILE", index.clone().into_os_string()),
            ("GIT_ATTR_NOSYSTEM", "1".into()),
            ("GIT_WORK_TREE", worktree.into_os_string()),
        ];
        let prefix = format!("--prefix={}/", dir.display().to_string().replace('\\', "/"));
        let (autocrlf, eol) = self.line_endings()?;
        let autocrlf_arg = format!("core.autocrlf={autocrlf}");
        let eol_arg = format!("core.eol={eol}");
        let tree_attributes = scratch.join(format!("attributes-{}", rand::random::<u32>()));
        let source = self.attributes_for_tree(tree, &tree_attributes, setting.as_deref())?;
        let attributes_arg = format!("core.attributesFile={}", source.display());
        let mut checkout = vec![
            "-c",
            autocrlf_arg.as_str(),
            "-c",
            eol_arg.as_str(),
            "-c",
            attributes_arg.as_str(),
            "checkout-index",
            "-f",
            &prefix,
        ];
        match paths {
            Some(paths) => {
                if paths.is_empty() {
                    return Ok(());
                }
                checkout.push("--");
                checkout.extend(paths.iter().map(String::as_str));
            }
            None => checkout.push("-a"),
        }
        let done = self
            .run_env(&["read-tree", tree], &env, None)
            .and_then(|_| self.run_env(&checkout, &env, None));
        let _ = std::fs::remove_file(&index);
        let _ = std::fs::remove_file(&tree_attributes);
        done.map(|_| ())
    }

    /// Give checks their own index, HEAD, and work tree for the exact candidate. Only object reads borrow the
    /// source repository. The snapshot keeps the fork marker for the publish guard.
    #[track_caller]
    pub fn checkout_for_checks(&self, tree: &str, dir: &Path) -> Result<()> {
        self.materialize_snapshot(dir, tree, |snapshot| {
            let head = snapshot.run(&[
                "-c",
                "user.name=Zodchi",
                "-c",
                "user.email=flow@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                tree,
                "-m",
                "Flow verification snapshot",
            ])?;
            snapshot.run_env(
                &[
                    "reset",
                    "--hard",
                    "--quiet",
                    "--no-recurse-submodules",
                    head.trim(),
                ],
                &[("GIT_ATTR_NOSYSTEM", "1".into())],
                None,
            )?;
            Ok(())
        })
    }

    #[track_caller]
    pub fn init_snapshot(&self, dir: &Path) -> Result<Git> {
        let (snapshot, _) = self.init_snapshot_with_setting(dir)?;
        Ok(snapshot)
    }

    /// Scope the source setting to initialization, tree preparation and the final config write.
    pub fn materialize_snapshot(
        &self,
        dir: &Path,
        tree: &str,
        checkout: impl FnOnce(&Git) -> Result<()>,
    ) -> Result<()> {
        let (snapshot, setting) = {
            let setting = self.attributes_setting()?;
            let layout = if reuse_settings() && setting == "/dev/null" {
                self.try_bind_snapshot_layout(backend())
            } else {
                None
            };
            let (snapshot, setting) =
                self.init_snapshot_using_layout(dir, setting, layout.as_ref())?;
            self.prepare_snapshot_attributes_with_layout(
                &snapshot,
                tree,
                setting.as_deref(),
                layout.as_ref(),
            )?;
            (snapshot, setting)
        };
        checkout(&snapshot)?;
        self.finish_snapshot_attributes_using(&snapshot, setting.as_deref())
    }

    pub(super) fn init_snapshot_with_setting(&self, dir: &Path) -> Result<(Git, Option<String>)> {
        self.init_snapshot_using_layout(dir, self.attributes_setting()?, None)
    }

    fn init_snapshot_using_layout(
        &self,
        dir: &Path,
        setting: String,
        layout: Option<&BoundSnapshotLayout<'_>>,
    ) -> Result<(Git, Option<String>)> {
        let (setting, info) = self.validate_attributes_sources_using(setting, layout)?;
        let format;
        let objects;
        let (format, objects) = if let Some(layout) = layout {
            (layout.object_format(), layout.objects())
        } else {
            format = self.run(&["rev-parse", "--show-object-format"])?;
            objects = self.run(&[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ])?;
            (format.as_str(), objects.as_str())
        };
        let snapshot = Git::new(dir);
        snapshot.run(&[
            "init",
            "--quiet",
            "--template=",
            "--object-format",
            format.trim(),
        ])?;
        let (autocrlf, eol) = self.line_endings()?;
        snapshot.run(&["config", "--local", "core.autocrlf", &autocrlf])?;
        snapshot.run(&["config", "--local", "core.eol", &eol])?;
        snapshot.run(&[
            "config",
            "--local",
            "core.attributesFile",
            &self.attributes_file_using(setting.as_deref())?,
        ])?;
        let info = if setting.is_some() {
            info
        } else {
            self.info_attributes_path()?
        };
        match std::fs::symlink_metadata(&info) {
            Ok(meta) if meta.is_file() => {
                std::fs::create_dir_all(dir.join(".git").join("info"))?;
                std::fs::copy(&info, dir.join(".git").join("info").join("attributes"))?;
            }
            Ok(_) => {
                return fail(format!(
                    "Cannot copy non-regular attributes file {}.",
                    info.display()
                ))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        std::fs::write(
            dir.join(".git")
                .join("objects")
                .join("info")
                .join("alternates"),
            objects,
        )?;
        self.copy_fork_marker(&snapshot)?;
        Ok((snapshot, setting))
    }

    pub(super) fn ordinary_line_endings(&self) -> Option<(String, String)> {
        let out = self
            .output(
                &[
                    "config",
                    "--local",
                    "--includes",
                    "--null",
                    "--get-regexp",
                    r"^core\.(autocrlf|eol)$",
                ],
                &[],
                None,
            )
            .ok()?;
        if !out.stderr.is_empty() {
            return None;
        }
        match out.status.code() {
            Some(1) if out.stdout.is_empty() => return Some(("false".into(), "native".into())),
            Some(0) => {}
            _ => return None,
        }
        let records = std::str::from_utf8(&out.stdout).ok()?.strip_suffix('\0')?;
        let mut autocrlf = None;
        let mut eol = None;
        for record in records.split('\0') {
            let (key, value) = record.split_once('\n')?;
            match (key, value) {
                ("core.autocrlf", "true" | "false" | "input") if autocrlf.is_none() => {
                    autocrlf = Some(value);
                }
                ("core.eol", "native" | "lf" | "crlf") if eol.is_none() => eol = Some(value),
                _ => return None,
            }
        }
        Some((
            autocrlf.unwrap_or("false").into(),
            eol.unwrap_or("native").into(),
        ))
    }

    // `native` is Git's default when core.eol is unset. Set it explicitly to
    // mask a global value, including in snapshots initialized by Git itself.
    pub(super) fn line_endings(&self) -> Result<(String, String)> {
        self.line_endings_using(reuse_settings())
    }

    pub(super) fn line_endings_using(&self, folded: bool) -> Result<(String, String)> {
        if folded {
            if let Some(settings) = self.ordinary_line_endings() {
                return Ok(settings);
            }
        }
        let read = |key: &str, default: &str, boolean: bool| -> Result<String> {
            let mut args = vec!["config", "--local", "--includes"];
            if boolean {
                args.push("--bool");
            }
            args.extend(["--get", key]);
            let out = self.output(&args, &[], None)?;
            match out.status.code() {
                Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned()),
                Some(1) => Ok(default.to_owned()),
                _ => fail(format!(
                    "cannot read local Git configuration {key}: {}",
                    String::from_utf8_lossy(&out.stderr)
                )),
            }
        };
        let raw = read("core.autocrlf", "false", false)?;
        let autocrlf = if raw.eq_ignore_ascii_case("input") {
            "input".to_owned()
        } else {
            read("core.autocrlf", "false", true)?
        };
        Ok((autocrlf, read("core.eol", "native", false)?))
    }

    /// Repository-only attributes configuration, anchored to the original worktree.
    pub fn attributes_file(&self) -> Result<String> {
        let setting = self.attributes_setting()?;
        self.resolve_attributes_file(&setting)
    }

    pub(super) fn attributes_file_using(&self, setting: Option<&str>) -> Result<String> {
        match setting {
            Some(value) => self.resolve_attributes_file(value),
            None => self.attributes_file(),
        }
    }

    pub(super) fn attributes_setting(&self) -> Result<String> {
        let out = self.output(
            &[
                "config",
                "--local",
                "--includes",
                "--path",
                "--get",
                "core.attributesFile",
            ],
            &[],
            None,
        )?;
        match out.status.code() {
            Some(1) => Ok("/dev/null".into()),
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_owned()),
            _ => fail(format!(
                "cannot read local Git configuration core.attributesFile: {}",
                String::from_utf8_lossy(&out.stderr)
            )),
        }
    }

    pub(super) fn resolve_attributes_file(&self, value: &str) -> Result<String> {
        // Git accepts this sentinel on Windows too, although Rust treats
        // its leading slash as rooted without a drive, not absolute.
        if value == "/dev/null" {
            return Ok(value.to_owned());
        }
        let path = Path::new(value);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let root = self.run(&["rev-parse", "--show-toplevel"])?;
            let root = Path::new(root.trim());
            Self::validate_attributes_path(&root.join(path))?;
            let mut relative = PathBuf::new();
            for part in path.components() {
                match part {
                    std::path::Component::CurDir => {}
                    std::path::Component::ParentDir => {
                        if !relative.pop() {
                            return fail("Relative attributes file leaves the repository.");
                        }
                    }
                    std::path::Component::Normal(part) => relative.push(part),
                    _ => return fail("Invalid relative attributes file path."),
                }
            }
            root.join(relative)
        };
        let value = absolute.to_string_lossy();
        #[cfg(windows)]
        let value = value.replace('\\', "/");
        #[cfg(not(windows))]
        let value = value.into_owned();
        Ok(value)
    }

    // A tracked configured source belongs to the materialized tree, even when
    // that tree deletes it. Untracked sources retain their live lookup.
    pub(super) fn attributes_for_tree(
        &self,
        tree: &str,
        destination: &Path,
        setting: Option<&str>,
    ) -> Result<PathBuf> {
        self.attributes_for_tree_with_layout(tree, destination, setting, None)
    }

    fn attributes_for_tree_with_layout(
        &self,
        tree: &str,
        destination: &Path,
        setting: Option<&str>,
        layout: Option<&BoundSnapshotLayout<'_>>,
    ) -> Result<PathBuf> {
        let configured = PathBuf::from(self.attributes_file_using(setting)?);
        let root;
        let root = match layout {
            Some(layout) => layout.top_level(),
            None => {
                root = self.run(&["rev-parse", "--show-toplevel"])?;
                root.as_str()
            }
        };
        let Ok(relative) = configured.strip_prefix(Path::new(root.trim())) else {
            return Ok(configured);
        };
        let Some(path) = relative.to_str() else {
            return Ok(configured);
        };
        let ignore_case =
            self.output(&["config", "--bool", "--get", "core.ignorecase"], &[], None)?;
        let ignore_case = ignore_case.status.success()
            && String::from_utf8_lossy(&ignore_case.stdout).trim() == "true";
        let lookup = |tree: &str| -> Result<Option<String>> {
            if self.exists_at(tree, path)? {
                return Ok(Some(path.to_owned()));
            }
            if !ignore_case {
                return Ok(None);
            }
            let out = self.output(&["ls-tree", "-r", "-z", "--name-only", tree], &[], None)?;
            if !out.status.success() {
                return fail(format!("cannot list attributes source in {tree}"));
            }
            Ok(String::from_utf8_lossy(&out.stdout)
                .split('\0')
                .find(|name| name.to_lowercase() == path.replace('\\', "/").to_lowercase())
                .map(str::to_owned))
        };
        let tree_path = lookup(tree)?;
        let head = self.output(&["rev-parse", "--verify", "HEAD"], &[], None)?;
        let tracked = tree_path.is_some() || (head.status.success() && lookup("HEAD")?.is_some());
        if !tracked {
            return Ok(configured);
        }
        if let Some(tree_path) = tree_path {
            let Some((mode, kind, _)) = self.entry_at(tree, &tree_path)? else {
                return fail("Tracked attributes source disappeared from tree.");
            };
            if kind != "blob" || !mode.starts_with("100") {
                return fail(format!(
                    "Cannot read non-regular tracked attributes file {path}."
                ));
            }
            if let Some(bytes) = self.show(tree, &tree_path)? {
                std::fs::write(destination, bytes)?;
            }
        }
        Ok(destination.to_path_buf())
    }

    pub fn prepare_snapshot_attributes(&self, snapshot: &Git, tree: &str) -> Result<()> {
        self.prepare_snapshot_attributes_using(snapshot, tree, None)
    }

    pub(super) fn prepare_snapshot_attributes_using(
        &self,
        snapshot: &Git,
        tree: &str,
        setting: Option<&str>,
    ) -> Result<()> {
        self.prepare_snapshot_attributes_with_layout(snapshot, tree, setting, None)
    }

    fn prepare_snapshot_attributes_with_layout(
        &self,
        snapshot: &Git,
        tree: &str,
        setting: Option<&str>,
        layout: Option<&BoundSnapshotLayout<'_>>,
    ) -> Result<()> {
        // Keep this inside .git so reset cannot overwrite it before conversion.
        let destination = snapshot.root.join(".git").join("zodchi-attributes");
        let source = self.attributes_for_tree_with_layout(tree, &destination, setting, layout)?;
        if source == destination {
            // A relative config survives moving the newly created snapshot.
            snapshot.run(&[
                "config",
                "--local",
                "core.attributesFile",
                ".git/zodchi-attributes",
            ])?;
        }
        Ok(())
    }

    pub fn finish_snapshot_attributes(&self, snapshot: &Git) -> Result<()> {
        self.finish_snapshot_attributes_using(snapshot, None)
    }

    pub(super) fn finish_snapshot_attributes_using(
        &self,
        snapshot: &Git,
        setting: Option<&str>,
    ) -> Result<()> {
        let current = snapshot.attributes_file()?;
        let snapshot_root = snapshot.run(&["rev-parse", "--show-toplevel"])?;
        if Path::new(&current) == Path::new(snapshot_root.trim()).join(".git/zodchi-attributes") {
            let configured = self.attributes_file_using(setting)?;
            let root = self.run(&["rev-parse", "--show-toplevel"])?;
            let Ok(relative) = Path::new(&configured).strip_prefix(Path::new(root.trim())) else {
                return fail("Tracked attributes source is outside the repository.");
            };
            snapshot.run(&[
                "config",
                "--local",
                "core.attributesFile",
                &relative.to_string_lossy(),
            ])?;
        }
        Ok(())
    }

    pub fn validate_attributes_sources(&self) -> Result<()> {
        self.validated_attributes_sources().map(|_| ())
    }

    pub(super) fn validated_attributes_sources(&self) -> Result<(Option<String>, PathBuf)> {
        self.validate_attributes_sources_using(self.attributes_setting()?, None)
    }

    fn validate_attributes_sources_using(
        &self,
        setting: String,
        layout: Option<&BoundSnapshotLayout<'_>>,
    ) -> Result<(Option<String>, PathBuf)> {
        let configured = self.resolve_attributes_file(&setting)?;
        let info = match layout {
            Some(layout) => layout.common_dir().join("info").join("attributes"),
            None => self.info_attributes_path()?,
        };
        for path in [Path::new(&configured), info.as_path()] {
            Self::validate_attributes_path(path)?;
        }
        Ok((reuse_settings().then_some(setting), info))
    }

    pub fn validate_attributes_path(path: &Path) -> Result<()> {
        // /dev/null is the sentinel used to suppress user-global attributes.
        if path == Path::new("/dev/null") {
            return Ok(());
        }
        let mut current = PathBuf::new();
        for part in path.components() {
            current.push(part);
            // A Windows prefix alone (especially `\\?\`) is not a
            // filesystem path. Probe it only after the root is appended.
            if matches!(part, std::path::Component::Prefix(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return fail(format!(
                        "Cannot read attributes through link {}.",
                        current.display()
                    ))
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}
