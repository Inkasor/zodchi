use super::{check_under, disk_path, plain_file, RealFiles};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use z3::Process;

fn invalid() -> io::Error {
    io::Error::other("unsafe workspace")
}

fn stem(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<(u32, u64, u32)> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut u32) -> i32;
    }
    let mut info = [0u32; 13];
    // The buffer has the layout and size of BY_HANDLE_FILE_INFORMATION.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info[7],
        (u64::from(info[11]) << 32) | u64::from(info[12]),
        info[10],
    ))
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<(u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino(), meta.nlink()))
}

#[cfg(not(any(windows, unix)))]
fn identity(_: &File) -> io::Result<(u64, u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

impl RealFiles {
    fn root(&self) -> io::Result<PathBuf> {
        if !z3::GateTree::quiet(self) {
            return Err(invalid());
        }
        self.cwd.canonicalize()
    }

    fn case(&self, root: &Path, path: &str) -> io::Result<(PathBuf, PathBuf)> {
        let name = path.strip_prefix("cases/base/").ok_or_else(invalid)?;
        let base = name.strip_suffix(".case").ok_or_else(invalid)?;
        if !stem(base) {
            return Err(invalid());
        }
        check_under(root, &root.join("cases/base"), true)?;
        check_under(root, &root.join("target"), true)?;
        Ok((
            root.join(path),
            root.join("target")
                .join(format!(".z3-{}-{name}", self.run.get())),
        ))
    }

    fn restoring(&self) -> bool {
        self.restoring.get()
    }

    fn source(&self, root: &Path, path: &str) -> io::Result<(PathBuf, PathBuf, PathBuf, PathBuf)> {
        if !include_str!("../../config/write.txt")
            .lines()
            .any(|line| line == path)
        {
            return Err(invalid());
        }
        let file = root.join(path);
        check_under(root, &file, false)?;
        let target = root.join("target");
        check_under(root, &target, true)?;
        let name = path.replace('/', "-");
        let base = format!(".z3-{}-source-{name}", self.run.get());
        Ok((
            file,
            target.join(format!("{base}-original")),
            target.join(format!("{base}-candidate")),
            target.join(format!("{base}-swap")),
        ))
    }

    fn source_bytes(&self, root: &Path, path: &str) -> io::Result<Vec<u8>> {
        let (file, original, candidate, _) = self.source(root, path)?;
        let bytes = Self::leaf(&file)?.ok_or_else(invalid)?;
        let count = identity(&File::open(&file)?)?.2;
        if count != 1
            && !(count == 2 && (Self::owned(&file, &original)? || Self::owned(&file, &candidate)?))
        {
            return Err(invalid());
        }
        Ok(bytes)
    }

    fn leaf(path: &Path) -> io::Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(path) {
            Ok(meta) if plain_file(&meta) => fs::read(path).map(Some),
            Ok(_) => Err(invalid()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn owned(path: &Path, anchor: &Path) -> io::Result<bool> {
        if Self::leaf(path)?.is_none() || Self::leaf(anchor)?.is_none() {
            return Ok(false);
        }
        let a = identity(&File::open(path)?)?;
        let b = identity(&File::open(anchor)?)?;
        Ok(a == b && a.2 == 2)
    }

    pub(super) fn head(&self) -> io::Result<String> {
        if ["GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return Err(invalid());
        }
        let head = self.git(&["rev-parse", "--verify", "HEAD"])?;
        let head = std::str::from_utf8(&head).map_err(|_| invalid())?.trim();
        if !matches!(head.len(), 40 | 64)
            || !head
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid());
        }
        Ok(head.to_owned())
    }
    pub(super) fn status(&self) -> io::Result<Vec<u8>> {
        self.git(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])
    }
    fn git(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        let output = std::process::Command::new("git")
            .current_dir(&self.cwd)
            .arg("--no-optional-locks")
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()?;
        if !output.status.success() {
            return Err(invalid());
        }
        Ok(output.stdout)
    }

    pub(super) fn prove(
        &self,
        input: &z3::TrialInput<'_>,
    ) -> Result<(Vec<String>, io::Result<z3::ProcessOutput>), String> {
        let work = || -> io::Result<_> {
            let root = self.root()?;
            if input.root != "cases"
                || input.program != "target/debug/z3-cases"
                || input.args != ["{cases}", "target/debug/zodchi.exe"]
            {
                return Err(invalid());
            }
            if z3::GateTree::inspect(self, "z3-cases.txt")?.is_none() {
                return Err(invalid());
            }
            let cases = root.join("cases");
            let base = cases.join("base");
            check_under(&root, &base, true)?;
            let runner = root.join("target/debug/z3-cases.exe");
            let program = root.join("target/debug/zodchi.exe");
            check_under(&root, &runner, false)?;
            check_under(&root, &program, false)?;
            let manifest = root.join("engine/Cargo.toml");
            if self.trusted() && manifest.try_exists()? {
                check_under(&root, &manifest, false)?;
                let output = std::process::Command::new("cargo")
                    .args(z3::PROOF_BUILD)
                    .current_dir(&root)
                    .output()?;
                if !output.status.success() {
                    return Err(io::Error::other("proof rebuild failed"));
                }
                check_under(&root, &runner, false)?;
                check_under(&root, &program, false)?;
            }
            let mut names = Vec::new();
            for entry in fs::read_dir(base)? {
                let entry = entry?;
                let name = entry.file_name().into_string().map_err(|_| invalid())?;
                let Some(case_stem) = name.strip_suffix(".case") else {
                    return Err(invalid());
                };
                if !stem(case_stem) || !plain_file(&fs::symlink_metadata(entry.path())?) {
                    return Err(invalid());
                }
                names.push(case_stem.to_owned());
            }
            names.sort();
            let process = super::process::RealProcess {
                cwd: Some(&root),
                temp: None,
            };
            let output = process.start(runner.as_os_str(), &input.argv(cases.as_os_str()));
            Ok((names, output))
        };
        work().map_err(|e| format!("cannot prove workspace: {e}"))
    }
}

impl RealFiles {
    pub(super) fn trusted(&self) -> bool {
        if !cfg!(windows) || self.cwd.as_os_str().is_empty() {
            return false;
        }
        let Some(trusted) = std::env::var_os("Z3_TRUSTED_ROOT") else {
            return false;
        };
        match (
            self.cwd.canonicalize(),
            PathBuf::from(trusted).canonicalize(),
            std::env::current_dir().and_then(|p| p.canonicalize()),
        ) {
            (Ok(root), Ok(trusted), Ok(current)) => {
                root.is_dir() && root == trusted && root == current
            }
            _ => false,
        }
    }
}

impl z3::GateTree for RealFiles {
    fn quiet(&self) -> bool {
        self.run.get() != 0 && self.trusted()
    }

    fn inspect(&self, path: &str) -> io::Result<Option<Vec<u8>>> {
        let root = self.root()?;
        if path == "z3-cases.txt" || path == "z3-gate.txt" {
            let file = root.join(disk_path(path));
            check_under(&root, &file, false)?;
            let bytes = fs::read(file)?;
            let expected: &[u8] = if path == "z3-cases.txt" {
                include_bytes!("../../config/cases.txt")
            } else {
                include_bytes!("../../config/gate.txt")
            };
            if bytes != expected {
                return Err(invalid());
            }
            return Ok(Some(bytes));
        }
        if include_str!("../../config/write.txt")
            .lines()
            .any(|line| line == path)
        {
            return self.source_bytes(&root, path).map(Some);
        }
        let (file, anchor) = self.case(&root, path)?;
        let bytes = Self::leaf(&file)?;
        if bytes.is_some() && !Self::owned(&file, &anchor)? {
            return Err(invalid());
        }
        Ok(bytes)
    }

    fn outside(&self, targets: &[&str]) -> io::Result<String> {
        let root = self.root()?;
        let declaration = self.inspect("z3-cases.txt")?.ok_or_else(invalid)?;
        let mut sources = Vec::new();
        for target in targets {
            if include_str!("../../config/write.txt")
                .lines()
                .any(|line| line == *target)
            {
                self.source_bytes(&root, target)?;
                sources.push(*target);
            } else {
                let (file, anchor) = self.case(&root, target)?;
                if Self::leaf(&file)?.is_some() && !Self::owned(&file, &anchor)? {
                    return Err(invalid());
                }
            }
        }
        sources.sort_unstable();
        sources.dedup();
        let head = self.head()?;
        let prefix = self.git(&["rev-parse", "--show-prefix"])?;
        let prefix = std::str::from_utf8(&prefix)
            .map_err(|_| invalid())?
            .strip_suffix('\n')
            .ok_or_else(invalid)?;
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend_from_slice(targets);
        let tracked = self.git(&args)?;
        if !tracked.is_empty() && !tracked.ends_with(&[0]) {
            return Err(invalid());
        }
        let mut tracked: Vec<&[u8]> = tracked
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .collect();
        tracked.sort_unstable();
        if tracked != sources.iter().map(|p| p.as_bytes()).collect::<Vec<_>>() {
            return Err(invalid());
        }
        let status = self.status()?;
        if !status.is_empty() && !status.ends_with(&[0]) {
            return Err(invalid());
        }
        for entry in status.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
            let (source, path) = if let Some(path) = entry.strip_prefix(b" M ") {
                (true, path)
            } else if let Some(path) = entry.strip_prefix(b"?? ") {
                (false, path)
            } else {
                return Err(invalid());
            };
            let mut allowed = false;
            for target in targets {
                if path == format!("{prefix}{target}").as_bytes() {
                    if source && sources.contains(target) {
                        let (file, _, candidate, _) = self.source(&root, target)?;
                        allowed = Self::owned(&file, &candidate)?;
                    } else if !source && !sources.contains(target) {
                        let (file, anchor) = self.case(&root, target)?;
                        allowed = Self::owned(&file, &anchor)?;
                    }
                    break;
                }
            }
            if !allowed {
                return Err(invalid());
            }
        }
        Ok(format!(
            "{head}:{}:{}",
            self.run.get(),
            z3::checksum(&declaration)
        ))
    }

    fn replace(&self, path: &str, before: Option<&[u8]>, after: Option<&[u8]>) -> io::Result<()> {
        let root = self.root()?;
        if let (Some(before), Some(after)) = (before, after) {
            let (file, original, candidate, swap) = self.source(&root, path)?;
            if self.source_bytes(&root, path)? != before {
                return Err(invalid());
            }
            if self.restoring() {
                if !Self::owned(&file, &candidate)?
                    || Self::leaf(&original)?.as_deref() != Some(after)
                    || identity(&File::open(&original)?)?.2 != 1
                    || Self::leaf(&swap)?.is_some()
                {
                    return Err(invalid());
                }
                let handle = OpenOptions::new().write(true).open(&original)?;
                if identity(&handle)?.2 != 1 {
                    return Err(invalid());
                }
                handle.set_modified(std::time::SystemTime::now())?;
                handle.sync_all()?;
                drop(handle);
                fs::rename(&original, &file)?;
                return fs::remove_file(&candidate);
            }
            match Self::leaf(&original)? {
                Some(_) if Self::owned(&file, &original)? => {}
                Some(_) => return Err(invalid()),
                None => {
                    if identity(&File::open(&file)?)?.2 != 1 {
                        return Err(invalid());
                    }
                    fs::hard_link(&file, &original)?;
                }
            }
            match Self::leaf(&candidate)? {
                Some(bytes) => {
                    if bytes != after {
                        return Err(invalid());
                    }
                    let count = identity(&File::open(&candidate)?)?.2;
                    if count != 1 && !(count == 2 && Self::owned(&candidate, &swap)?) {
                        return Err(invalid());
                    }
                }
                None => {
                    if Self::leaf(&swap)?.is_some() {
                        return Err(invalid());
                    }
                    let mut output = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&candidate)?;
                    output.write_all(after)?;
                    output.sync_all()?;
                }
            }
            if Self::leaf(&swap)?.is_none() {
                fs::hard_link(&candidate, &swap)?;
            } else if !Self::owned(&candidate, &swap)? {
                return Err(invalid());
            }
            fs::rename(&swap, &file)?;
            if !Self::owned(&file, &candidate)? {
                return Err(invalid());
            }
            return Ok(());
        }
        let (file, anchor) = self.case(&root, path)?;
        match (before, after) {
            (None, Some(bytes)) => {
                if Self::leaf(&file)?.is_some() {
                    return Err(invalid());
                }
                match Self::leaf(&anchor)? {
                    Some(existing) => {
                        if existing != bytes || identity(&File::open(&anchor)?)?.2 != 1 {
                            return Err(invalid());
                        }
                    }
                    None => {
                        let mut output = OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&anchor)?;
                        output.write_all(bytes)?;
                        output.sync_all()?;
                    }
                }
                fs::hard_link(&anchor, &file)?;
                if !Self::owned(&file, &anchor)? {
                    return Err(invalid());
                }
                Ok(())
            }
            (Some(bytes), None) => {
                if Self::leaf(&file)?.as_deref() != Some(bytes) || !Self::owned(&file, &anchor)? {
                    return Err(invalid());
                }
                fs::remove_file(&file)?;
                fs::remove_file(&anchor)
            }
            _ => Err(invalid()),
        }
    }
}
