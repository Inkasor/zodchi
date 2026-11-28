use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub struct World {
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
}

// A command in flight is needed to observe waits while fake turns are held.
// Its record is appended on completion, just as the Node recorder does.
#[allow(dead_code)]
pub struct PendingCommand {
    thread: thread::JoinHandle<(io::Result<(i32, String, String)>, Value)>,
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
            let root = fs::canonicalize(root)?;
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
                    Ok(()) => break fs::canonicalize(candidate)?,
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => i += 1,
                    Err(e) => return Err(e),
                }
            }
        };
        let dir = root.join(name);
        let home = dir.join("home");
        let zhome = dir.join("zodchi-home");
        let codex = dir.join("codex-home");
        let roles = dir.join("roles");
        for p in [&home, &zhome, &codex, &roles, out] {
            fs::create_dir_all(p)?;
        }
        fs::write(codex.join("fake-auth.json"), "{}")?;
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
        })
    }
    pub fn command(
        &mut self,
        program: &Path,
        args: &[String],
        cwd: &Path,
    ) -> io::Result<(i32, String, String)> {
        let n = self.commands.len();
        let stdout = self.out.join(format!("{n}.stdout"));
        let stderr = self.out.join(format!("{n}.stderr"));
        let mut entry = json!({"program": program.to_string_lossy(), "argv": args, "cwd": cwd.to_string_lossy(), "code": null, "stdout": null, "stderr": null, "timedOut": false});
        let result = (|| -> io::Result<(i32, String, String)> {
            if let Some(index) = args.iter().position(|arg| arg == "--list") {
                if let Some(path) = args.get(index + 1) {
                    if let Ok(bytes) = fs::read(cwd.join(path)) {
                        entry["inputBytes"] = json!(bytes);
                    }
                }
            }
            let mut child = Command::new(program)
                .args(args)
                .current_dir(cwd)
                .env("HOME", &self.home)
                .env("USERPROFILE", &self.home)
                .env("ZODCHI_HOME", &self.zhome)
                .env("CODEX_HOME", &self.codex)
                .env("ZODCHI_CHECK_SLOT_DIR", self.dir.join("check-slot"))
                .env(
                    "ZODCHI_CODEX_BIN",
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../../scripts/e2e/fake-codex.mjs"),
                )
                .env("ZODCHI_ROLES", &self.roles)
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .stdin(Stdio::null())
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?)
                .spawn()?;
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
