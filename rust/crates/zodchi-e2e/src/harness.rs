use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

// A harness process runs one scenario against the build selected by its runner.
static BIN_DIR: OnceLock<PathBuf> = OnceLock::new();
static OWNED_WORLD: OnceLock<PathBuf> = OnceLock::new();
const FAILED_MARKER: &str = ".zodchi-e2e-failed";
const DELETE_PREFIX: &str = ".zodchi-delete-";

pub(crate) fn remove_with_retry(root: &Path) -> io::Result<()> {
    let parent = root
        .parent()
        .ok_or_else(|| io::Error::other("missing world parent"))?;
    let name = root
        .file_name()
        .ok_or_else(|| io::Error::other("missing world name"))?;
    let record = parent.join(format!("{DELETE_PREFIX}{}", name.to_string_lossy()));
    if let Err(error) = fs::write(&record, b"zodchi cleanup\n") {
        removed_or_absent(root, Err(error))?;
    }
    finish_removal(root, &record)
}

// Another shard may have completed either step. A missing descendant during
// recursive removal is only a success if the target itself has disappeared.
fn removed_or_absent(path: &Path, result: io::Result<()>) -> io::Result<()> {
    result.or_else(|error| match fs::symlink_metadata(path) {
        Err(check) if check.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    })
}

fn finish_removal(root: &Path, record: &Path) -> io::Result<()> {
    removed_or_absent(root, fs::remove_dir_all(root))?;
    removed_or_absent(record, fs::remove_file(record))
}

fn native_world_name(name: &str) -> bool {
    name.starts_with("zodchi-e2e-") || name.starts_with("zodchi-native-owner-")
}

fn retry_removals(parent: &Path, eligible: impl Fn(&str) -> bool) -> io::Result<()> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Some(target_name) = name.strip_prefix(DELETE_PREFIX) else {
            continue;
        };
        if !eligible(target_name)
            || Path::new(target_name).file_name().is_none()
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
            || fs::read(entry.path()).ok().as_deref() != Some(b"zodchi cleanup\n")
        {
            continue;
        }
        let target = parent.join(target_name);
        match fs::symlink_metadata(&target) {
            Ok(info) if plain_directory(&info) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => continue,
        }
        let _ = finish_removal(&target, &entry.path());
    }
    Ok(())
}

// Only an explicitly completed failure receives a marker. An interrupted process
// has no marker and is never mistaken for an expired failure.
pub(crate) fn expire_failed_worlds(parent: &Path) -> io::Result<()> {
    let now = std::time::SystemTime::now();
    retry_removals(parent, native_world_name)?;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !native_world_name(&name) {
            continue;
        }
        let metadata = match fs::symlink_metadata(entry.path()) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !plain_directory(&metadata) {
            continue;
        }
        if name.starts_with("zodchi-native-owner-") {
            let owner = entry.path();
            let _ = retry_removals(&owner, |_| true);
            if let Ok(children) = fs::read_dir(&owner) {
                for child in children.flatten() {
                    let Ok(info) = fs::symlink_metadata(child.path()) else {
                        continue;
                    };
                    if !plain_directory(&info) {
                        continue;
                    }
                    let marker = child.path().join(FAILED_MARKER);
                    let expired = fs::symlink_metadata(marker)
                        .ok()
                        .filter(|m| m.file_type().is_file())
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| now.duration_since(t).ok())
                        .is_some_and(|age| age >= Duration::from_secs(7 * 24 * 60 * 60));
                    if expired {
                        let _ = remove_with_retry(&child.path());
                    }
                }
            }
            let owned =
                fs::read(owner.join(".zodchi-owner")).ok().as_deref() == Some(b"native scratch\n");
            let empty = fs::read_dir(&owner).ok().is_some_and(|entries| {
                entries.into_iter().all(|entry| {
                    entry.ok().is_some_and(|item| {
                        item.file_name() == "bin" || item.file_name() == ".zodchi-owner"
                    })
                })
            });
            if owned && empty {
                let _ = remove_with_retry(&owner);
                continue;
            }
        }
        let marker = entry.path().join(FAILED_MARKER);
        let Ok(info) = fs::symlink_metadata(marker) else {
            continue;
        };
        if !info.file_type().is_file() {
            continue;
        }
        let Ok(age) = info
            .modified()
            .and_then(|time| now.duration_since(time).map_err(io::Error::other))
        else {
            continue;
        };
        if age >= Duration::from_secs(7 * 24 * 60 * 60) {
            // A failure to remove one world must not stop a later scenario.
            let _ = remove_with_retry(&entry.path());
        }
    }
    Ok(())
}

fn plain_directory(metadata: &fs::Metadata) -> bool {
    metadata.is_dir() && !metadata.file_type().is_symlink() && !reparse_point(metadata)
}

#[cfg(windows)]
fn reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

pub(crate) fn mark_failed_world(root: &Path) -> io::Result<()> {
    fs::write(root.join(FAILED_MARKER), b"failed\n")
}

pub(crate) fn finish_owned_world(passed: bool) {
    let Some(root) = OWNED_WORLD.get() else {
        return;
    };
    finish_world(root, passed, env::var_os("ZODCHI_E2E_KEEP").is_some());
}

fn finish_world(root: &Path, passed: bool, keep: bool) {
    if keep {
        return;
    }
    if passed {
        if let Err(error) = remove_with_retry(root) {
            eprintln!("could not remove world {}: {error}", root.display());
        }
    } else if let Err(error) = mark_failed_world(root) {
        eprintln!("could not mark world {}: {error}", root.display());
    }
}

pub fn set_bin_dir(bin: PathBuf) {
    BIN_DIR.set(bin).expect("binary directory selected once");
}

pub fn selected_codex_fixture(flow: bool) -> io::Result<PathBuf> {
    let bin = BIN_DIR.get().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "missing selected --bin-dir for Fake Codex",
        )
    })?;
    native_fixture(bin, flow)
}

fn native_fixture(bin: &Path, flow: bool) -> io::Result<PathBuf> {
    let name = if flow {
        "zodchi-e2e-fake-codex-flow"
    } else {
        "zodchi-e2e-fake-codex"
    };
    let path = bin.join(format!("{name}{}", env::consts::EXE_SUFFIX));
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing native Fake Codex executable in --bin-dir: {}",
                path.display()
            ),
        ));
    }
    Ok(path)
}

// The real path as Node's fs.realpathSync gives it. On Windows fs::canonicalize returns the verbatim
// form (a drive path behind the \\?\ prefix), which the product would then receive in argv, prompts and CODEX_HOME while the
// Node side passes the plain drive path: a different stimulus, not a value that differs between runs.
pub fn real_path(path: &Path) -> io::Result<PathBuf> {
    let real = fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let text = real.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(real)
}

/// What `World::piped_command` observed.
pub struct Piped {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub eof: Option<Instant>,
    pub entered: Option<Instant>,
    pub timed_out: bool,
}

pub struct World {
    checkout: PathBuf,
    command_fixture: Option<(PathBuf, PathBuf)>,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub home: PathBuf,
    pub zhome: PathBuf,
    pub codex: PathBuf,
    pub roles: PathBuf,
    pub dir: PathBuf,
    pub out: PathBuf,
    pub commands: Vec<Value>,
    pub assertions: Vec<Value>,
    pub flow: bool,
}

fn fixture_checkout() -> io::Result<PathBuf> {
    // CI supplies the checkout on the runner that downloaded the harness.
    // A locally built harness also supports the oracle's scratch launch cwd.
    let checkout = env::var_os("ZODCHI_E2E_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."));
    let checkout = env::current_dir()?.join(checkout);
    if !checkout.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "missing checkout {} (set ZODCHI_E2E_ROOT to the checkout)",
                checkout.display()
            ),
        ));
    }
    Ok(checkout)
}

type RecordedCommand = (io::Result<(i32, String, String)>, Value);

// A command in flight is needed to observe waits while fake turns are held.
// Its record is appended on completion, just as the Node recorder does.
#[allow(dead_code)]
pub struct PendingCommand {
    thread: thread::JoinHandle<RecordedCommand>,
}

#[allow(dead_code)]
impl PendingCommand {
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    pub fn finish(self, world: &mut World) -> io::Result<(i32, String, String)> {
        let (result, record) = self
            .thread
            .join()
            .map_err(|_| io::Error::other("command thread panicked"))?;
        world.commands.push(record);
        result
    }
}

impl World {
    #[allow(dead_code)]
    pub fn start_command(
        &self,
        program: &Path,
        args: &[String],
        cwd: &Path,
    ) -> io::Result<PendingCommand> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let out = self.out.join(format!("pending-{id}"));
        fs::create_dir_all(&out)?;
        let mut worker = Self {
            checkout: self.checkout.clone(),
            command_fixture: self.command_fixture.clone(),
            root: self.root.clone(),
            repo: self.repo.clone(),
            home: self.home.clone(),
            zhome: self.zhome.clone(),
            codex: self.codex.clone(),
            roles: self.roles.clone(),
            dir: self.dir.clone(),
            out,
            commands: vec![Value::Null; self.commands.len()],
            assertions: vec![],
            flow: self.flow,
        };
        let program = program.to_owned();
        let args = args.to_owned();
        let cwd = cwd.to_owned();
        Ok(PendingCommand {
            thread: thread::spawn(move || {
                let result = worker.command(&program, &args, &cwd);
                let record = worker
                    .commands
                    .pop()
                    .expect("command always records its result");
                (result, record)
            }),
        })
    }
    pub fn new(out: &Path, scratch: Option<&Path>) -> io::Result<Self> {
        Self::for_scenario(out, scratch, "gateway-wait-keys-first-missing")
    }
    pub fn for_scenario(out: &Path, scratch: Option<&Path>, name: &str) -> io::Result<Self> {
        let root = if let Some(root) = scratch {
            let root = real_path(root)?;
            if fs::read_dir(&root)?.next().is_some() {
                return Err(io::Error::other("scratch root must be empty"));
            }
            root
        } else {
            let base = env::temp_dir();
            let mut i = 0;
            loop {
                let candidate = base.join(format!("zodchi-e2e-{}-{i}", std::process::id()));
                match fs::create_dir(&candidate) {
                    Ok(()) => {
                        let root = real_path(&candidate)?;
                        let _ = OWNED_WORLD.set(root.clone());
                        break root;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => i += 1,
                    Err(e) => return Err(e),
                }
            }
        };
        Self::at_root(out, root, name, true)
    }

    // A scenario can create another independently configured fixture under the
    // same scratch root. Move the shared receipt vectors into it so command and
    // assertion order stays identical to the Node recorder.
    pub fn next_fixture(&mut self, name: &str) -> io::Result<Self> {
        self.next_fixture_with_auth(name, true)
    }

    pub fn next_unsigned_fixture(&mut self, name: &str) -> io::Result<Self> {
        self.next_fixture_with_auth(name, false)
    }

    pub fn checkout(&self) -> io::Result<PathBuf> {
        real_path(&self.checkout)
    }

    fn next_fixture_with_auth(&mut self, name: &str, signed_in: bool) -> io::Result<Self> {
        let mut next = Self::at_root(&self.out, self.root.clone(), name, signed_in)?;
        next.commands = std::mem::take(&mut self.commands);
        next.assertions = std::mem::take(&mut self.assertions);
        Ok(next)
    }

    fn at_root(out: &Path, root: PathBuf, name: &str, signed_in: bool) -> io::Result<Self> {
        let checkout = fixture_checkout()?;
        let dir = root.join(name);
        let home = dir.join("home");
        let zhome = dir.join("zodchi-home");
        let codex = dir.join("codex-home");
        let roles = dir.join("roles");
        for p in [&home, &zhome, &codex, &roles, out] {
            fs::create_dir_all(p)?;
        }
        if signed_in {
            fs::write(codex.join("fake-auth.json"), "{}")?;
        }
        for (name, value) in [
            (
                "ask.json",
                json!({"description":"plain text","mode":"expert","model":"fake-model","effort":"low"}),
            ),
            (
                "structured.json",
                json!({"mode":"expert","model":"fake-model","effort":"low","schema":"structured.schema.json"}),
            ),
            (
                "structured.schema.json",
                json!({"type":"object","properties":{"codexHome":{"type":"string"}},"required":["codexHome"],"additionalProperties":false}),
            ),
            (
                "picture.json",
                json!({"kind":"image","mode":"expert","model":"fake-model","effort":"low"}),
            ),
            (
                "builder.json",
                json!({"mode":"work","model":"fake-model","effort":"low","sandbox":"workspace-write","mcpServers":[]}),
            ),
            (
                "judge.json",
                json!({"kind":"decisions","mode":"expert","model":"fake-model","timeoutMin":5}),
            ),
        ] {
            fs::write(roles.join(name), serde_json::to_vec(&value)?)?;
        }
        Ok(Self {
            checkout,
            command_fixture: None,
            root,
            repo: dir.join("repo"),
            home,
            zhome,
            codex,
            roles,
            dir,
            out: out.to_owned(),
            commands: vec![],
            assertions: vec![],
            flow: false,
        })
    }

    // Once selected, every child in this world must use this CLI and fixture.
    pub fn set_command_fixture(&mut self, program: &Path, fixture: PathBuf) -> io::Result<()> {
        if !fixture.is_absolute() || !fixture.is_file() {
            return Err(io::Error::other(format!(
                "expected an absolute fixture file: {}",
                fixture.display()
            )));
        }
        self.command_fixture = Some((program.to_owned(), fixture));
        Ok(())
    }

    fn spawn(
        &self,
        command: &mut Command,
        overrides: &[(&str, &str)],
        entry: &mut Value,
    ) -> io::Result<Child> {
        let fixture = if let Some((program, fixture)) = &self.command_fixture {
            if program != Path::new(command.get_program()) {
                return Err(io::Error::other(format!(
                    "trial fixture requires CLI {}, got {}",
                    program.display(),
                    Path::new(command.get_program()).display()
                )));
            }
            Some(fixture.clone())
        } else if command.get_program() == "git"
            || overrides.iter().any(|(key, _)| *key == "ZODCHI_CODEX_BIN")
        {
            None
        } else {
            BIN_DIR
                .get()
                .map(|bin| native_fixture(bin, self.flow))
                .transpose()?
        };
        // Give each child the isolated World environment.
        command
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("ZODCHI_HOME", &self.zhome)
            .env("CODEX_HOME", &self.codex)
            .env_remove("ZODCHI_CHECK_SLOTS")
            .env_remove("ZODCHI_CHECK_SLOT_DIR")
            .env("ZODCHI_CHECK_SLOT_DIR", self.dir.join("check-slot"))
            .env_remove("ZODCHI_CODEX_BIN")
            .env(
                "ZODCHI_ROLES",
                if self.flow {
                    self.checkout.join("roles")
                } else {
                    self.roles.clone()
                },
            )
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST");
        if self.flow {
            command.env_remove("ZODCHI_FLOW_CUT");
        }
        if let Some(fixture) = &fixture {
            command.env("ZODCHI_CODEX_BIN", fixture);
        }
        command.envs(overrides.iter().copied());
        let Some(fixture) = fixture else {
            return command.spawn();
        };

        // Read the configured value after all overrides, at the spawn boundary.
        let actual = command
            .get_envs()
            .find(|(key, _)| *key == "ZODCHI_CODEX_BIN")
            .and_then(|(_, value)| value);
        if actual != Some(fixture.as_os_str()) {
            return Err(io::Error::other(format!(
                "trial fixture requires ZODCHI_CODEX_BIN={}, got {actual:?}",
                fixture.display()
            )));
        }
        let actual = actual
            .and_then(std::ffi::OsStr::to_str)
            .ok_or_else(|| io::Error::other("fixture path cannot be recorded as UTF-8"))?
            .to_owned();
        let child = command.spawn()?;
        entry["codexBin"] = json!(actual);
        Ok(child)
    }

    /// A command the scenario spawns itself with stdout piped and stderr inherited (cli-submit-pipe). The record
    /// is created before the spawn and finalized on every path, a failed spawn included. Stderr goes to a file, so
    /// a detached worker inheriting the handle cannot keep it open; its bytes are recorded and then copied to this
    /// process's stderr, where the inherited stream would have put them. Child exit, stdout EOF and the hold
    /// `marker` are observed together: an early exit is recorded with its status while the marker is still
    /// awaited, and only a child killed at a deadline is recorded as timed out. `on_marker` runs once when the
    /// marker appears; `after_marker` bounds the exit and EOF from then on.
    #[allow(clippy::too_many_arguments)]
    pub fn piped_command(
        &mut self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        marker: &Path,
        marker_timeout: Duration,
        after_marker: Duration,
        on_marker: impl FnOnce(),
    ) -> io::Result<Piped> {
        use std::io::{Read, Write};
        use std::sync::mpsc;
        let n = self.commands.len();
        let mut entry = json!({"program": program.to_string_lossy(), "argv": args, "cwd": cwd.to_string_lossy(), "code": null, "stdout": "", "stderr": "", "stdoutBytes": [], "stderrBytes": [], "timedOut": false});
        let stderr_file = self.out.join(format!("{n}.stderr"));
        let spawned = File::create(&stderr_file).and_then(|err| {
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(err);
            self.spawn(&mut command, &[], &mut entry)
        });
        self.commands.push(entry);
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                self.commands[n]["error"] = json!(e.to_string());
                return Err(e);
            }
        };
        let mut stdout = child.stdout.take().expect("stdout is piped");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send((result, Instant::now()));
        });
        let start = Instant::now();
        let mut on_marker = Some(on_marker);
        let mut piped = Piped {
            code: None,
            stdout: vec![],
            stderr: vec![],
            eof: None,
            entered: None,
            timed_out: false,
        };
        let mut status = None;
        let mut read: Option<io::Result<Vec<u8>>> = None;
        let mut failure: Option<io::Error> = None;
        loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(s) => status = s,
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            if read.is_none() {
                if let Ok((result, at)) = rx.try_recv() {
                    read = Some(result);
                    piped.eof = Some(at);
                }
            }
            if piped.entered.is_none() && marker.exists() {
                piped.entered = Some(Instant::now());
                if let Some(f) = on_marker.take() {
                    f();
                }
            }
            if status.is_some() && read.is_some() && piped.entered.is_some() {
                break;
            }
            let deadline = match piped.entered {
                None => start + marker_timeout,
                Some(at) => at + after_marker,
            };
            if Instant::now() >= deadline {
                failure = Some(io::Error::new(
                    io::ErrorKind::TimedOut,
                    match piped.entered {
                        None => format!("timed out waiting for {}", marker.display()),
                        Some(_) => "submit or stdout timed out".to_owned(),
                    },
                ));
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if status.is_none() {
            // Killed at a deadline (or after a failed status query): the only case recorded as timed out.
            piped.timed_out = true;
            let _ = child.kill();
            status = child.wait().ok();
        }
        if read.is_none() {
            // A grandchild may still hold the pipe after the kill; record what arrived, not a hang.
            if let Ok((result, at)) = rx.recv_timeout(Duration::from_secs(2)) {
                read = Some(result);
                piped.eof = Some(at);
            }
        }
        piped.code = status.and_then(|s| s.code());
        match read {
            Some(Ok(bytes)) => piped.stdout = bytes,
            Some(Err(e)) => {
                failure.get_or_insert(e);
            }
            None => {}
        }
        piped.stderr = fs::read(&stderr_file).unwrap_or_default();
        let entry = &mut self.commands[n];
        entry["code"] = json!(piped.code);
        entry["stdout"] = json!(String::from_utf8_lossy(&piped.stdout));
        entry["stderr"] = json!(String::from_utf8_lossy(&piped.stderr));
        entry["stdoutBytes"] = json!(piped.stdout);
        entry["stderrBytes"] = json!(piped.stderr);
        entry["timedOut"] = json!(piped.timed_out);
        if let Some(e) = &failure {
            entry["error"] = json!(e.to_string());
        }
        let _ = io::stderr().write_all(&piped.stderr);
        match failure {
            Some(e) => Err(e),
            None => Ok(piped),
        }
    }

    pub fn command(
        &mut self,
        program: &Path,
        args: &[String],
        cwd: &Path,
    ) -> io::Result<(i32, String, String)> {
        self.command_with_env(program, args, cwd, &[])
    }

    /// Apply per-invocation overrides after the isolated fixture environment.
    /// Flow cut points must affect only the command that requests them.
    #[allow(dead_code)]
    pub fn command_with_env(
        &mut self,
        program: &Path,
        args: &[String],
        cwd: &Path,
        overrides: &[(&str, &str)],
    ) -> io::Result<(i32, String, String)> {
        let n = self.commands.len();
        let stdout = self.out.join(format!("{n}.stdout"));
        let stderr = self.out.join(format!("{n}.stderr"));
        let mut entry = json!({"program": program.to_string_lossy(), "argv": args, "cwd": cwd.to_string_lossy(), "code": null, "stdout": null, "stderr": null, "timedOut": false});
        let result = (|| -> io::Result<(i32, String, String)> {
            if args.len() >= 4 && args[..3] == ["flow", "wave", "validate"] {
                fn snapshot(path: &Path) -> io::Result<Option<Vec<u8>>> {
                    match fs::read(path) {
                        Ok(bytes) => Ok(Some(bytes)),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                        Err(e) => Err(e),
                    }
                }
                let plan = cwd.join(&args[3]);
                let bytes = snapshot(&plan)?;
                let mut packages = Vec::new();
                if let Some(value) = bytes
                    .as_ref()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                {
                    if let Some(items) = value["packages"].as_array() {
                        for item in items {
                            if let Some(name) = item["args"].as_str() {
                                let file = cwd.join(name);
                                packages.push(json!({"path": file, "bytes": snapshot(&file)?}));
                            }
                        }
                    }
                }
                entry["waveInputs"] =
                    json!({"plan": {"path": plan, "bytes": bytes}, "packages": packages});
            }
            if let Some(index) = args.iter().position(|arg| arg == "--list") {
                if let Some(path) = args.get(index + 1) {
                    if let Ok(bytes) = fs::read(cwd.join(path)) {
                        entry["inputBytes"] = json!(bytes);
                    }
                }
            }
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?);
            let mut child = self.spawn(&mut command, overrides, &mut entry)?;
            let deadline = Instant::now() + Duration::from_secs(120);
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    entry["timedOut"] = json!(true);
                    child.kill()?;
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(25));
            };
            let code = status.code().unwrap_or(-1);
            entry["code"] = json!(code);
            let out_bytes = fs::read(stdout)?;
            let err_bytes = fs::read(stderr)?;
            entry["stdoutBytes"] = json!(out_bytes);
            entry["stderrBytes"] = json!(err_bytes);
            let out = String::from_utf8_lossy(&out_bytes).into_owned();
            let err = String::from_utf8_lossy(&err_bytes).into_owned();
            entry["stdout"] = json!(out);
            entry["stderr"] = json!(err);
            if entry["timedOut"] == true {
                return Err(io::Error::other("command timed out"));
            }
            if code == -1073741502 {
                return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
            }
            Ok((code, out, err))
        })();
        if let Err(e) = &result {
            entry["error"] = json!(e.to_string());
        }
        self.commands.push(entry);
        result
    }
    pub fn assertion(&mut self, name: String, passed: bool) -> io::Result<()> {
        self.assertions
            .push(json!({"name": &name, "passed": passed}));
        if passed {
            Ok(())
        } else {
            Err(io::Error::other(format!("assertion failed: {name}")))
        }
    }
    pub fn prompt(&self, name: &str, text: &str) -> io::Result<PathBuf> {
        let path = self.dir.join("prompts").join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, text)?;
        Ok(path)
    }
    pub fn release(&self, key: &str) -> io::Result<()> {
        fs::write(self.codex.join(format!("fake-release-{key}")), "")
    }
    pub fn wait_entered(&self, key: &str, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        while !self.codex.join(format!("fake-entered-{key}")).exists() {
            if Instant::now() >= deadline {
                return Err(io::Error::other(format!("timed out waiting for {key}")));
            }
            thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test gets its own output folder; the world creates its own scratch root.
    fn world(name: &str) -> (World, PathBuf) {
        let out = env::temp_dir().join(format!("zodchi-e2e-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&out);
        (World::for_scenario(&out, None, name).unwrap(), out)
    }

    fn cleanup(w: World, out: PathBuf) {
        let _ = fs::remove_dir_all(&w.root);
        let _ = fs::remove_dir_all(out);
    }

    fn node(script: &str) -> (PathBuf, Vec<String>) {
        (PathBuf::from("node"), vec!["-e".into(), script.into()])
    }

    #[test]
    fn world_retention_respects_completion_and_keep() -> io::Result<()> {
        let parent = env::temp_dir().join(format!("zodchi-retention-test-{}", std::process::id()));
        fs::create_dir_all(&parent)?;
        let passed = parent.join("zodchi-e2e-pass");
        let failed = parent.join("zodchi-e2e-fail");
        let kept = parent.join("zodchi-e2e-kept");
        let interrupted = parent.join("zodchi-e2e-interrupted");
        for root in [&passed, &failed, &kept, &interrupted] {
            fs::create_dir_all(root)?;
        }
        finish_world(&passed, true, false);
        finish_world(&failed, false, false);
        finish_world(&kept, true, true);
        expire_failed_worlds(&parent)?;
        assert!(!passed.exists());
        assert!(failed.exists() && kept.exists() && interrupted.exists());
        let marker = fs::OpenOptions::new()
            .write(true)
            .open(failed.join(FAILED_MARKER))?;
        marker
            .set_times(fs::FileTimes::new().set_modified(
                std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60),
            ))?;
        expire_failed_worlds(&parent)?;
        assert!(!failed.exists());
        assert!(kept.exists() && interrupted.exists());
        fs::remove_dir_all(parent)?;
        Ok(())
    }

    #[test]
    fn retry_requires_cleanup_record() -> io::Result<()> {
        let parent = env::temp_dir().join(format!("zodchi-retry-test-{}", std::process::id()));
        fs::create_dir_all(&parent)?;
        let unrelated = parent.join("zodchi-delete-world-operator");
        let retry = parent.join("zodchi-e2e-retry");
        fs::create_dir(&unrelated)?;
        fs::create_dir(&retry)?;
        fs::write(
            parent.join(".zodchi-delete-zodchi-e2e-retry"),
            b"zodchi cleanup\n",
        )?;
        expire_failed_worlds(&parent)?;
        assert!(unrelated.exists());
        assert!(!retry.exists());
        fs::remove_dir_all(parent)
    }

    #[test]
    fn recorded_removal_accepts_a_completed_retry() -> io::Result<()> {
        let parent = env::temp_dir().join(format!("zodchi-shard-retry-{}", std::process::id()));
        fs::create_dir_all(&parent)?;
        let target = parent.join("zodchi-e2e-pass");
        let record = parent.join(".zodchi-delete-zodchi-e2e-pass");
        fs::create_dir(&target)?;
        fs::write(&record, b"zodchi cleanup\n")?;
        retry_removals(&parent, native_world_name)?;
        // The owner resumes after another shard consumed both the target and record.
        finish_removal(&target, &record)?;
        remove_with_retry(&target)?;
        assert!(!record.exists());
        assert!(!target.exists());
        fs::remove_dir_all(parent)
    }

    #[test]
    fn next_fixture_preserves_receipts_and_isolates_environment() {
        let (mut first, out) = world("first-fixture");
        first.assertion("first".into(), true).unwrap();
        let second = first.next_fixture("second-fixture").unwrap();
        assert_eq!(second.root, first.root);
        assert_ne!(second.repo, first.repo);
        assert_ne!(second.home, first.home);
        assert_eq!(second.assertions.len(), 1);
        assert!(first.assertions.is_empty());
        assert!(second.codex.join("fake-auth.json").is_file());
        cleanup(second, out);
    }

    #[test]
    fn native_fixture_requires_the_lane_executable_in_the_selected_build() {
        let (w, out) = world("native-fixture-paths");
        let bin = w.dir.join("selected build");
        fs::create_dir(&bin).unwrap();
        let gateway = bin.join(format!("zodchi-e2e-fake-codex{}", env::consts::EXE_SUFFIX));
        let flow = bin.join(format!(
            "zodchi-e2e-fake-codex-flow{}",
            env::consts::EXE_SUFFIX
        ));

        fs::write(&gateway, "").unwrap();
        assert_eq!(native_fixture(&bin, false).unwrap(), gateway);
        let error = native_fixture(&bin, true).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains(&flow.display().to_string()));

        fs::remove_file(&gateway).unwrap();
        fs::write(&flow, "").unwrap();
        assert_eq!(native_fixture(&bin, true).unwrap(), flow);
        let error = native_fixture(&bin, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains(&gateway.display().to_string()));
        cleanup(w, out);
    }

    #[test]
    fn trial_fixture_rejects_a_different_cli_before_spawn() {
        let (mut w, out) = world("trial-fixture-mismatch");
        let cwd = w.dir.clone();
        let fixture = cwd.join("selected-fixture");
        fs::write(&fixture, "").unwrap();
        let cli = cwd.join("expected-cli");
        let wrong = cwd.join("wrong-cli");
        w.set_command_fixture(&cli, fixture).unwrap();

        let err = w.command(&wrong, &[], &cwd).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "trial fixture requires CLI {}, got {}",
                cli.display(),
                wrong.display()
            )
        );
        assert!(w.commands[0].get("codexBin").is_none());
        cleanup(w, out);
    }

    #[test]
    fn piped_command_records_stderr_and_an_early_exit_without_the_marker() {
        let (mut w, out) = world("early-exit");
        let (program, args) = node(
            r"process.stdout.write('{}\n'); process.stderr.write('diagnostic\n'); process.exit(3)",
        );
        let marker = w.codex.join("fake-entered-never");
        let cwd = w.dir.clone();
        let result = w.piped_command(
            &program,
            &args,
            &cwd,
            &marker,
            Duration::from_millis(1500),
            Duration::from_secs(8),
            || {},
        );
        let error = result.err().expect("the missing marker fails");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let entry = w.commands[0].clone();
        assert_eq!(entry["code"], 3);
        assert_eq!(entry["timedOut"], false);
        assert_eq!(entry["stderrBytes"], json!(b"diagnostic\n".to_vec()));
        assert_eq!(entry["stdoutBytes"], json!(b"{}\n".to_vec()));
        assert!(entry["error"].is_string());
        cleanup(w, out);
    }

    #[test]
    fn piped_command_records_a_kill_at_the_deadline_as_timed_out() {
        let (mut w, out) = world("deadline");
        let (program, args) = node("setTimeout(() => {}, 30000)");
        let marker = w.codex.join("fake-entered-never");
        let cwd = w.dir.clone();
        let result = w.piped_command(
            &program,
            &args,
            &cwd,
            &marker,
            Duration::from_millis(500),
            Duration::from_secs(8),
            || {},
        );
        assert!(result.is_err());
        assert_eq!(w.commands[0]["timedOut"], true);
        cleanup(w, out);
    }

    #[test]
    fn piped_command_records_a_failed_spawn() {
        let (mut w, out) = world("spawn-failure");
        let marker = w.codex.join("fake-entered-never");
        let cwd = w.dir.clone();
        let result = w.piped_command(
            Path::new("zodchi-e2e-no-such-program"),
            &[],
            &cwd,
            &marker,
            Duration::from_millis(100),
            Duration::from_secs(1),
            || {},
        );
        assert!(result.is_err());
        assert_eq!(w.commands.len(), 1);
        assert!(w.commands[0]["error"].is_string());
        assert_eq!(w.commands[0]["code"], Value::Null);
        cleanup(w, out);
    }

    #[test]
    fn piped_command_waits_for_a_marker_written_after_the_exit() {
        let (mut w, out) = world("late-marker");
        let marker = w.codex.join("fake-entered-late");
        // A grandchild writes the marker after the child exited, as a detached worker does.
        let script = format!(
            "process.stdout.write('x'); require('child_process').spawn(process.execPath, ['-e', 'setTimeout(() => require(\"fs\").writeFileSync(' + JSON.stringify({}) + ', \"\"), 300)'], {{ detached: true, stdio: 'ignore' }}).unref()",
            serde_json::to_string(&marker.to_string_lossy()).unwrap()
        );
        let (program, args) = node(&script);
        let cwd = w.dir.clone();
        let mut ran = false;
        let piped = w
            .piped_command(
                &program,
                &args,
                &cwd,
                &marker,
                Duration::from_secs(10),
                Duration::from_secs(8),
                || ran = true,
            )
            .unwrap();
        assert!(ran);
        assert_eq!(piped.code, Some(0));
        assert_eq!(piped.stdout, b"x");
        assert!(piped.eof.is_some() && piped.entered.is_some());
        assert_eq!(w.commands[0]["timedOut"], false);
        cleanup(w, out);
    }
}
