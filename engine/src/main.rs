mod process;
mod workspace;

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

fn disk_path(path: &str) -> &str {
    match path {
        "z3-cases.txt" => "config/cases.txt",
        "z3-write.txt" => "config/write.txt",
        "z3-gate.txt" => "config/gate.txt",
        _ => path,
    }
}

fn timing_frames(receipt: &str) -> Option<(&str, Vec<&str>)> {
    let (header, _) = receipt.split_once('\n')?;
    let reason = header.strip_prefix("!frames: ")?;
    let mut frames = Vec::new();
    for entry in reason.split(", ") {
        let (frame, values) = entry.split_once(' ')?;
        if !matches!(frame, "hot_check_ms" | "edit_build_ms") {
            return None;
        }
        let (actual, limit) = values.split_once(" > ")?;
        let parse = |s: &str| {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                s.parse::<u64>().ok()
            }
        };
        if parse(actual)? <= parse(limit)? {
            return None;
        }
        frames.push(frame);
    }
    Some((reason, frames))
}

#[cfg(windows)]
fn cpu_sample() -> Option<u8> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    fn read() -> Option<[u64; 3]> {
        let (mut idle, mut kernel, mut user) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        // Each pointer refers to a writable FILETIME-compatible value.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let value = |time: FileTime| (u64::from(time.high) << 32) | u64::from(time.low);
        Some([value(idle), value(kernel), value(user)])
    }
    let before = read()?;
    std::thread::sleep(std::time::Duration::from_secs(1));
    let after = read()?;
    let idle = after[0].checked_sub(before[0])?;
    let kernel = after[1].checked_sub(before[1])?;
    let user = after[2].checked_sub(before[2])?;
    let total = kernel.checked_add(user)?;
    let busy = total.checked_sub(idle)?;
    if total == 0 {
        return None;
    }
    Some(((u128::from(busy) * 100) / u128::from(total)) as u8)
}

#[cfg(not(windows))]
fn cpu_sample() -> Option<u8> {
    None
}

struct RealFiles {
    restoring: std::cell::Cell<bool>,
    run: std::cell::Cell<u64>,
    read_only: bool,
    cwd: PathBuf,
    project_key: String,
}

impl z3::Files for RealFiles {
    fn clean_revision(&self) -> Result<String, String> {
        let failure = || "start: cannot verify Git workspace".to_owned();
        let revision = self.head().map_err(|_| failure())?;
        if !self.status().map_err(|_| failure())?.is_empty() {
            return Err("start: uncommitted changes".to_owned());
        }
        if !self.trusted() {
            return Err("start: set Z3_TRUSTED_ROOT to the trusted project directory".into());
        }
        Ok(revision)
    }

    fn proof_tree(&self, run: u64) -> Option<&dyn z3::GateTree> {
        self.run.set(run);
        Some(self)
    }

    fn check_proof(
        &self,
        run: u64,
        input: &z3::TrialInput<'_>,
    ) -> Result<(Vec<String>, io::Result<z3::ProcessOutput>), String> {
        self.run.set(run);
        self.prove(input)
    }

    fn read(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(disk_path(path)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => format!("{path}: not found"),
            _ => format!("{path}: {e}"),
        })
    }

    fn read_writer(&self, path: &str) -> Result<String, String> {
        let read = || -> io::Result<String> {
            if self.cwd.as_os_str().is_empty() {
                return Err(io::ErrorKind::NotFound.into());
            }
            let root = self.cwd.canonicalize()?;
            if !root.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            let source = root.join(disk_path(path));
            check_under(&root, &source, false)?;
            std::fs::read_to_string(source)
        };
        read().map_err(|_| "cannot read writer input".to_owned())
    }

    fn project_key(&self) -> &str {
        &self.project_key
    }

    fn land(&self, run: u64, prepared: &str, receipt: &str) -> Result<Option<String>, String> {
        use std::process::{Command, Stdio};
        if !self.trusted() {
            return Err("land: untrusted root".into());
        }
        let node = std::env::var_os("Z3_NODE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
            .ok_or("land: invalid Z3_NODE")?;
        let base = prepared
            .lines()
            .nth(4)
            .and_then(|s| s.split_once(':'))
            .ok_or("land: no base")?
            .0;
        let line = receipt.strip_prefix("+\n").ok_or("land: invalid receipt")?;
        let mut child = Command::new(node)
            .arg("scripts/land.mjs")
            .arg(run.to_string())
            .arg(base)
            .current_dir(&self.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "land: cannot start")?;
        let sent = child
            .stdin
            .take()
            .ok_or("land: no pipe")?
            .write_all(line.as_bytes());
        let output = child
            .wait_with_output()
            .map_err(|_| "land: check Git before retry")?;
        if !output.status.success() || sent.is_err() {
            return Err(format!(
                "land: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        ))
    }

    fn gate(
        &self,
        run: u64,
        phase: &str,
        prepared: &str,
        changes: &[(&str, &str, &str)],
        cases: &z3::ProposedCases<'_>,
    ) -> Result<String, String> {
        self.run.set(run);
        self.restoring.set(phase == "restore");
        match phase {
            "prepare" => {
                for name in ["Z3_NODE", "Z3_RUSTFMT"] {
                    let path = std::env::var_os(name)
                        .map(PathBuf::from)
                        .ok_or_else(|| format!("prepare: set {name} to an absolute file path"))?;
                    if !path.is_absolute() || !path.is_file() {
                        return Err(format!("prepare: set {name} to an absolute file path"));
                    }
                }
                let exe = std::env::current_exe()
                    .and_then(|path| path.canonicalize())
                    .map_err(|_| "prepare: cannot verify executable".to_owned())?;
                for profile in ["debug", "release"] {
                    let dir = self.cwd.join("target").join(profile);
                    match dir.canonicalize() {
                        Ok(dir) if exe.parent() == Some(dir.as_path()) => {
                            return Err("prepare: cannot run from target build directory".into());
                        }
                        Ok(_) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => return Err("prepare: cannot verify build directory".into()),
                    }
                    match dir.join("zodchi.exe").canonicalize() {
                        Ok(path) if path == exe => {
                            return Err("prepare: executable is a build target".into());
                        }
                        Ok(_) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(_) => return Err("prepare: cannot verify build target".into()),
                    }
                }
                if z3::GateTree::inspect(self, "z3-gate.txt")
                    .map_err(|_| "prepare: cannot verify z3-gate.txt".to_owned())?
                    .is_none()
                {
                    return Err("prepare: cannot verify z3-gate.txt".into());
                }
                let process = process::RealProcess {
                    cwd: Some(&self.cwd),
                    temp: None,
                };
                z3::prepare_formatted_gate_stage(self, &process, changes, cases)
            }
            "restore" => {
                z3::apply_gate_stage(self, prepared, changes, cases, true)?;
                Ok(String::new())
            }
            "check" => {
                let mut retries = 0;
                loop {
                    self.restoring.set(false);
                    z3::apply_gate_stage(self, prepared, changes, cases, false)?;
                    let receipt = self.check_trial(run, changes, cases)?;
                    let Some((reason, frames)) = timing_frames(&receipt) else {
                        return Ok(receipt);
                    };
                    let Some(cpu) = cpu_sample() else {
                        return Ok(receipt);
                    };
                    if !z3::timing_wait(cpu, &frames) {
                        return Ok(receipt);
                    }
                    self.restoring.set(true);
                    z3::apply_gate_stage(self, prepared, changes, cases, true)?;
                    if retries == 2 {
                        return Err("timing pending; resume last".into());
                    }
                    let mut stderr = io::stderr().lock();
                    let _ = writeln!(stderr, "timing: waiting ({cpu}% CPU): {reason}");
                    let _ = stderr.flush();
                    drop(stderr);
                    let mut consecutive = 0;
                    for _ in 0..60 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        let Some(cpu) = cpu_sample() else {
                            return Err("timing pending; resume last".into());
                        };
                        if cpu < 65 {
                            consecutive += 1;
                            if consecutive == 2 {
                                break;
                            }
                        } else {
                            consecutive = 0;
                        }
                    }
                    if consecutive < 2 {
                        return Err("timing pending; resume last".into());
                    }
                    retries += 1;
                }
            }
            _ => Err("unknown phase".into()),
        }
    }

    fn model(&self, key: &str, request: &str) -> Result<String, String> {
        let home = std::env::home_dir();
        let derived;
        let key = if key.ends_with(":plan") || key.ends_with(":write") {
            derived = z3::content_sensitive_key(key, request);
            derived.as_str()
        } else {
            key
        };
        z3::gateway_model(
            &process::RealProcess {
                cwd: None,
                temp: None,
            },
            &self.project_key,
            key,
            request,
            home.as_deref(),
            &self.cwd,
            |path, bytes| match bytes {
                Some(data) => {
                    std::fs::write(path, data)?;
                    if path.extension().is_some_and(|ext| ext == "prompt") {
                        if let Some(list) = std::env::var_os("ZODCHI_DENYLIST") {
                            let scan = std::env::var_os("Z3_GREP")
                                .map(PathBuf::from)
                                .or_else(|| {
                                    let git = std::process::Command::new("git")
                                        .arg("--exec-path")
                                        .output()
                                        .ok()?;
                                    let dir = std::str::from_utf8(&git.stdout).ok()?.trim();
                                    let root = Path::new(dir).ancestors().nth(3)?;
                                    Some(root.join("usr/bin/grep.exe"))
                                })
                                .filter(|p| p.is_absolute() && p.is_file())
                                .ok_or(io::ErrorKind::NotFound)?;
                            let result = std::process::Command::new(scan)
                                .args(["-c", "-i", "-F", "-f"])
                                .arg(list)
                                .arg(path)
                                .output();
                            if !matches!(result,Ok(ref check) if check.status.code()==Some(1)
                                  && String::from_utf8_lossy(&check.stdout).trim()=="0")
                            {
                                std::fs::remove_file(path)?;
                                return Err(io::ErrorKind::PermissionDenied.into());
                            }
                        }
                    }
                    Ok(())
                }
                None => std::fs::remove_file(path),
            },
        )
    }

    fn journal(&self) -> io::Result<z3::Opened<'_>> {
        let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
        if self.cwd.as_os_str().is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let path = home.join(format!(".z3-{}.journal", self.project_key));
        if self.read_only {
            let denied: z3::Commit<'_> =
                Box::new(|_, _| Err(io::ErrorKind::PermissionDenied.into()));
            let mut f = match std::fs::File::open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), denied)),
                Err(e) => return Err(e),
            };
            match f.try_lock_shared() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)?;
            return Ok((bytes, denied));
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).truncate(false).read(true).write(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::custom_flags(&mut opts, 0x8000_0000);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&path)?;
        match f.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
        f.sync_all()?;
        #[cfg(unix)]
        std::fs::File::open(&home)?.sync_all()?;
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes)?;
        let commit: z3::Commit<'_> = Box::new(move |at: usize, data: &[u8]| -> io::Result<()> {
            let at = at as u64;
            if f.stream_position()? != at {
                f.set_len(at)?;
                f.sync_all()?;
                f.seek(SeekFrom::Start(at))?;
            }
            f.write_all(data)?;
            f.sync_all()
        });
        Ok((bytes, commit))
    }
}

impl RealFiles {
    fn check_trial(
        &self,
        run: u64,
        changes: &[(&str, &str, &str)],
        cases: &z3::ProposedCases<'_>,
    ) -> Result<String, String> {
        let node = std::env::var_os("Z3_NODE")
            .map(PathBuf::from)
            .ok_or_else(|| "check: invalid Z3_NODE".to_owned())?;
        if !node.is_absolute() || !node.is_file() {
            return Err("check: invalid Z3_NODE".into());
        }
        let targets: Vec<&str> = changes
            .iter()
            .map(|(path, _, _)| *path)
            .chain(cases.keys().copied())
            .collect();
        let before = z3::GateTree::outside(self, &targets)
            .map_err(|_| "check: cannot inspect tree".to_owned())?;
        let output = std::process::Command::new(node)
            .args(["scripts/gate.mjs", "trial"])
            .current_dir(&self.cwd)
            .env("Z3_TRIAL_RUN", run.to_string())
            .env("Z3_TRIAL_PATHS", targets.join("\n"))
            .output();
        let after = z3::GateTree::outside(self, &targets)
            .map_err(|_| "check: cannot inspect tree".to_owned())?;
        if before != after {
            return Err("check: tree changed outside targets".into());
        }
        let output = output.map_err(|_| "cannot start check command".to_owned())?;
        z3::checked_receipt(&z3::ProcessOutput {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

fn link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    reparse(meta)
}

#[cfg(windows)]
fn reparse(meta: &std::fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(meta) & 0x400 != 0
}

#[cfg(not(windows))]
fn reparse(_: &std::fs::Metadata) -> bool {
    false
}

fn plain_file(meta: &std::fs::Metadata) -> bool {
    meta.is_file() && !link(meta)
}

fn check_under(project: &Path, path: &Path, directory: bool) -> io::Result<()> {
    let rel = path
        .strip_prefix(project)
        .map_err(|_| io::Error::other("outside project"))?;
    let count = rel.components().count();
    let mut current = project.to_path_buf();
    for (index, part) in rel.components().enumerate() {
        current.push(part);
        let meta = std::fs::symlink_metadata(&current)?;
        if link(&meta) {
            return Err(io::Error::other("unsafe path"));
        }
        let last = index + 1 == count;
        let ok = if last && !directory {
            plain_file(&meta)
        } else {
            meta.is_dir()
        };
        if !ok {
            return Err(io::Error::other("unsafe path"));
        }
    }
    Ok(())
}

/// Replace an explicit profile selector of a new run with its frozen level.
fn freeze_profile(args: &mut [String], project_key: &str) -> Result<(), String> {
    let index = match args.first().map(String::as_str) {
        Some("start" | "plan") => 1,
        Some("research") => 3,
        _ => return Ok(()),
    };
    let Some(selector) = args.get_mut(index) else {
        return Ok(());
    };
    if selector != "working" && !selector.starts_with("use_") {
        return Ok(());
    }
    let read = std::env::home_dir()
        .map(|home| std::fs::read_to_string(home.join(format!(".z3-{project_key}.presets"))));
    let table = match read {
        Some(Ok(table)) => table,
        Some(Err(e)) if e.kind() != io::ErrorKind::NotFound => {
            return Err(format!("cannot read presets: {e}"));
        }
        _ => z3::DEFAULT_PROFILES.to_owned(),
    };
    *selector = z3::select_profile(&table, selector)?;
    Ok(())
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().unwrap_or_default();
    let project_key = z3::checksum(cwd.as_os_str().as_encoded_bytes()).to_string();
    if let Err(message) = freeze_profile(&mut args, &project_key) {
        let _ = writeln!(io::stderr(), "z3: {message}");
        std::process::exit(2);
    }
    let files = RealFiles {
        restoring: std::cell::Cell::new(false),
        run: std::cell::Cell::new(0),
        read_only: matches!(args.as_slice(), [cmd] if cmd == "status" || cmd == "latest" || cmd == "handoff" || cmd == "cursor")
            || matches!(args.as_slice(), [cmd, _] if cmd == "since" || cmd == "run-status"),
        cwd,
        project_key,
    };
    let code = z3::entry(
        &args,
        &files,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    std::process::exit(code.into());
}
