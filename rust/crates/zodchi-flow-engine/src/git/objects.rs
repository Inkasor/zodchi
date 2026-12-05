use super::*;

pub(super) fn trace_batch(
    expression: &str,
    started: std::time::Instant,
    at: &std::panic::Location<'_>,
) {
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let process: Vec<String> = std::env::args().skip(1).take(3).collect();
    let line = serde_json::json!({ "pid": std::process::id(), "process": process, "git": ["cat-file", expression], "via": "batch", "ms": started.elapsed().as_millis() as u64, "at": format!("{}:{}", at.file(), at.line()) });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

impl Git {
    /// Persist a blob in the repository object database.
    pub fn write_blob(&self, bytes: &[u8]) -> Result<String> {
        if let Ok(repo) = gix::discover(&self.root) {
            if let Ok(id) = repo.write_blob(bytes) {
                return Ok(id.to_string());
            }
        }
        Ok(self
            .run_env(&["hash-object", "-w", "--stdin"], &[], Some(bytes))?
            .trim()
            .to_string())
    }

    /// Keep all plan blobs reachable while its journal remains replayable.
    pub fn pin_plan_blobs(&self, reference: &str, blobs: &[String]) -> Result<String> {
        let repo = gix::discover(&self.root)
            .map_err(|e| GatewayError(format!("Cannot open plan repository: {e}")))?;
        let mut entries = Vec::new();
        for (index, blob) in blobs.iter().enumerate() {
            let oid = gix::hash::ObjectId::from_hex(blob.as_bytes())
                .map_err(|e| GatewayError(format!("Invalid plan blob: {e}")))?;
            entries.push(gix::objs::tree::Entry {
                mode: gix::objs::tree::EntryKind::Blob.into(),
                filename: format!("{index:016x}").into(),
                oid,
            });
        }
        let tree = repo
            .write_object(gix::objs::Tree { entries })
            .map_err(|e| GatewayError(format!("Cannot write plan tree: {e}")))?;
        repo.reference(
            reference,
            tree.detach(),
            gix::refs::transaction::PreviousValue::Any,
            "retain apply plan",
        )
        .map_err(|e| GatewayError(format!("Cannot retain apply plan: {e}")))?;
        Ok(repo.common_dir().to_string_lossy().into_owned())
    }

    /// Read a blob through the shared object reader.
    pub fn read_blob(&self, oid: &str) -> Result<Option<Vec<u8>>> {
        if let Some((_, kind, _, bytes)) = self.batch(oid, true) {
            return Ok((kind == "blob").then_some(bytes));
        }
        let out = self.output(&["cat-file", "blob", oid], &[], None)?;
        Ok(out.status.success().then_some(out.stdout))
    }
    pub fn new(root: &Path) -> Git {
        Git {
            root: root.to_path_buf(),
            reader: Mutex::new(ReaderState::New),
        }
    }

    /// Stops the object reader of this handle; the next read starts a new one.
    /// The reader is a live child inside the repository, and Windows refuses to remove
    /// the directory of a running process: a caller that removes the repository calls this first.
    pub fn release_reader(&self) {
        if let Ok(mut state) = self.reader.lock() {
            if matches!(*state, ReaderState::Running(_)) {
                *state = ReaderState::New;
            }
        }
    }

    // None means the caller must use the original command, including for missing or ambiguous objects.
    #[track_caller]
    pub(super) fn batch(
        &self,
        expression: &str,
        contents: bool,
    ) -> Option<(String, String, String, Vec<u8>)> {
        if expression.contains(['\n', '\r', '\0']) {
            return None;
        }
        let started = std::time::Instant::now();
        let mut state = self.reader.lock().ok()?;
        if matches!(&*state, ReaderState::Running(b) if b.root != self.root || b.preview != PREVIEW.get())
        {
            *state = ReaderState::New;
        }
        if matches!(*state, ReaderState::New) {
            // cat-file caches replacement refs. Check once at startup; refs added while
            // this reader is alive are intentionally outside this check's scope.
            if !self.no_replacements(backend()) {
                *state = ReaderState::Failed;
                return None;
            }
            static MODES: OnceLock<bool> = OnceLock::new();
            let modes = *MODES.get_or_init(|| {
                self.output(&["cat-file", "--batch-check=%(objectmode)"], &[], Some(b""))
                    .is_ok_and(|o| o.status.success())
            });
            let format = if modes {
                "--batch-command=%(objectname) %(objecttype) %(objectsize) %(objectmode)"
            } else {
                "--batch-command=%(objectname) %(objecttype) %(objectsize)"
            };
            let mut command = self.command(&[]);
            command
                .args(["cat-file", format])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::process::CommandExt;
                let parent = unsafe { libc::getpid() };
                unsafe {
                    command.pre_exec(move || {
                        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        if libc::getppid() != parent {
                            return Err(std::io::Error::other("reader parent exited"));
                        }
                        Ok(())
                    });
                }
            }
            // On platforms without an enforced parent lifetime, retain the one-shot behavior.
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                *state = ReaderState::Failed;
                return None;
            }
            let start = std::time::Instant::now();
            let child = command.spawn();
            trace(&["cat-file", format], start, std::panic::Location::caller());
            *state = match child {
                Ok(mut child) => {
                    #[cfg(windows)]
                    // Before assignment the idle child exits on stdin EOF if its parent dies.
                    let job = match ReaderJob::attach(&child) {
                        Ok(job) => job,
                        Err(_) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            *state = ReaderState::Failed;
                            return None;
                        }
                    };
                    match (child.stdin.take(), child.stdout.take()) {
                        (Some(input), Some(output)) => ReaderState::Running(Batch {
                            child,
                            #[cfg(windows)]
                            _job: job,
                            input,
                            output: BufReader::new(output),
                            root: self.root.clone(),
                            preview: PREVIEW.get(),
                            modes,
                        }),
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            ReaderState::Failed
                        }
                    }
                }
                Err(_) => ReaderState::Failed,
            };
        }
        let ReaderState::Running(reader) = &mut *state else {
            return None;
        };
        // An exited child must not be used even if inherited pipe handles remain open.
        if !matches!(reader.child.try_wait(), Ok(None)) {
            *state = ReaderState::Failed;
            return None;
        }
        let result = (|| -> std::io::Result<_> {
            writeln!(
                reader.input,
                "{} {expression}",
                if contents { "contents" } else { "info" }
            )?;
            reader.input.flush()?;
            let mut header = String::new();
            if reader.output.read_line(&mut header)? == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            let header = header
                .strip_suffix('\n')
                .ok_or(std::io::ErrorKind::InvalidData)?;
            if header == format!("{expression} missing") {
                return Ok(None);
            }
            let fields: Vec<_> = header.split(' ').collect();
            if fields.len() != if reader.modes { 4 } else { 3 }
                || !fields[0].bytes().all(|b| b.is_ascii_hexdigit())
                || !matches!(fields[1], "blob" | "tree" | "commit" | "tag")
            {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let size: usize = fields[2]
                .parse()
                .map_err(|_| std::io::ErrorKind::InvalidData)?;
            let mode = if reader.modes {
                fields[3].to_owned()
            } else {
                String::new()
            };
            let mut bytes = Vec::new();
            if contents {
                bytes.resize(size, 0);
                reader.output.read_exact(&mut bytes)?;
                let mut newline = [0];
                reader.output.read_exact(&mut newline)?;
                if newline != *b"\n" {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            Ok(Some((
                fields[0].to_owned(),
                fields[1].to_owned(),
                mode,
                bytes,
            )))
        })();
        match result {
            Ok(Some(answer)) => {
                trace_batch(expression, started, std::panic::Location::caller());
                Some(answer)
            }
            Ok(None) => {
                trace_batch(expression, started, std::panic::Location::caller());
                None
            }
            Err(_) => {
                *state = ReaderState::Failed;
                None
            }
        }
    }

    /// The tree entry of a path in a commit: (mode, type, object id), or None when the commit has no such path. A
    /// commit Git cannot read is an error, never a missing path.
    #[track_caller]
    pub fn entry_at(&self, commit: &str, path: &str) -> Result<Option<(String, String, String)>> {
        if !commit.is_empty()
            && !commit.contains(':')
            && !commit.starts_with('-')
            && !commit.chars().any(char::is_whitespace)
            && !path.starts_with('/')
            && !path.ends_with('/')
            && !path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            if let Some((id, kind, mode, _)) = self.batch(&format!("{commit}:{path}"), false) {
                if matches!(
                    mode.as_str(),
                    "100644" | "100755" | "120000" | "040000" | "160000"
                ) {
                    return Ok(Some((mode, kind, id)));
                }
            }
        }
        let out = self.run(&["ls-tree", "-z", commit, "--", path])?;
        for entry in out.split('\0') {
            let Some((meta, name)) = entry.split_once('\t') else {
                continue;
            };
            if name != path {
                continue;
            }
            let mut f = meta.split(' ');
            if let (Some(mode), Some(kind), Some(id)) = (f.next(), f.next(), f.next()) {
                return Ok(Some((mode.to_string(), kind.to_string(), id.to_string())));
            }
        }
        Ok(None)
    }

    #[track_caller]
    pub fn exists_at(&self, commit: &str, path: &str) -> Result<bool> {
        Ok(self.entry_at(commit, path)?.is_some())
    }

    /// The bytes of a regular file (mode 100644 or 100755) in a commit, or None when the commit has no regular file at
    /// that path. A tracked link (mode 120000) is a blob holding its target, never shown as a file.
    #[track_caller]
    pub fn show(&self, commit: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let Some((mode, kind, id)) = self.entry_at(commit, path)? else {
            return Ok(None);
        };
        if kind != "blob" || !mode.starts_with("100") {
            return Ok(None);
        }
        if !commit.contains(':') {
            if let Some((_, kind, _, bytes)) = self.batch(&id, true) {
                if kind == "blob" {
                    return Ok(Some(bytes));
                }
            }
        }
        let out = self.output(&["cat-file", "blob", &id], &[], None)?;
        if !out.status.success() {
            return fail(format!("git cat-file {commit}:{path} failed"));
        }
        Ok(Some(out.stdout))
    }

    /// The blob id of bytes as they are, without the filters of `git add` (the id a patch is written against).
    #[track_caller]
    pub fn blob_of(&self, bytes: &[u8]) -> Result<String> {
        self.blob_of_with_backend(bytes, backend())
    }

    #[track_caller]
    pub(super) fn blob_of_with_backend(&self, bytes: &[u8], selected: Backend) -> Result<String> {
        match self.blob_of_local(bytes) {
            Ok(answer) => {
                trace_dispatch("blob_of", selected, None);
                if selected == Backend::Both {
                    compare_backend("blob_of", answer, self.blob_of_program(bytes))
                } else {
                    Ok(answer)
                }
            }
            Err(reason) => {
                trace_dispatch("blob_of", selected, Some(&reason));
                self.blob_of_program(bytes)
            }
        }
    }

    pub(super) fn blob_of_local(&self, bytes: &[u8]) -> std::result::Result<String, String> {
        // Identities cannot select a repository. Config selectors can, so only admit
        // the disabled system file and an absolute global file known not to exist.
        for (key, value) in std::env::vars_os() {
            let key = key.to_string_lossy().to_ascii_uppercase();
            if !key.starts_with("GIT_") {
                continue;
            }
            match key.as_str() {
                "GIT_AUTHOR_NAME"
                | "GIT_AUTHOR_EMAIL"
                | "GIT_AUTHOR_DATE"
                | "GIT_COMMITTER_NAME"
                | "GIT_COMMITTER_EMAIL"
                | "GIT_COMMITTER_DATE" => continue,
                "GIT_CONFIG_NOSYSTEM" if value == "1" => continue,
                "GIT_CONFIG_GLOBAL" => {
                    let path = Path::new(&value);
                    if path.is_absolute()
                        && std::fs::symlink_metadata(path)
                            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                    {
                        continue;
                    }
                }
                _ => {}
            }
            return Err(format!("environment: {key}"));
        }

        // Discovery can walk out of an empty .git directory. Require the actual
        // worktree and git directory, comparing physical paths for Windows too.
        let root = std::fs::canonicalize(&self.root).map_err(|_| "unresolved worktree")?;
        let git_dir = root.join(".git");
        if !git_dir.is_dir() || !self.full_ownership_trust() {
            return Err("not an owned conventional worktree".into());
        }
        let repo = gix::discover(&root).map_err(|_| "repository discovery failed")?;
        let worktree = repo
            .workdir()
            .and_then(|path| std::fs::canonicalize(path).ok());
        if worktree.as_deref() != Some(root.as_path())
            || std::fs::canonicalize(repo.git_dir()).ok().as_deref() != Some(git_dir.as_path())
        {
            return Err("repository layout mismatch".into());
        }
        let kind = repo.object_hash();
        let config = repo.config_snapshot();
        if kind != gix::hash::Kind::Sha1
            || config.string("extensions.objectFormat").is_some()
            || !config
                .string("core.repositoryFormatVersion")
                .is_some_and(|version| version == "0")
        {
            return Err("not a conventional SHA-1 repository format".into());
        }
        gix::objs::compute_hash(kind, gix::objs::Kind::Blob, bytes)
            .map(|id| id.to_string())
            .map_err(|_| "blob hash failed".into())
    }

    #[track_caller]
    pub(super) fn blob_of_program(&self, bytes: &[u8]) -> Result<String> {
        Ok(self
            .run_env(
                &["hash-object", "--no-filters", "--stdin"],
                &[],
                Some(bytes),
            )?
            .trim()
            .to_string())
    }

    /// The blob id of a file in the work tree as it is, or None when there is no such file.
    #[track_caller]
    pub fn blob_of_file(&self, rel: &str) -> Result<Option<String>> {
        match std::fs::read(self.root.join(rel)) {
            Ok(bytes) => Ok(Some(self.blob_of(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}
