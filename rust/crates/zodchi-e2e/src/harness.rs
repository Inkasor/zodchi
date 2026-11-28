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
    home: PathBuf,
    zhome: PathBuf,
    codex: PathBuf,
    roles: PathBuf,
    pub out: PathBuf,
    pub commands: Vec<Value>,
    pub assertions: Vec<Value>,
}

impl World {
    pub fn new(out: &Path, scratch: Option<&Path>) -> io::Result<Self> {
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
        let dir = root.join("gateway-wait-keys-first-missing");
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
            if args.first().is_some_and(|arg| arg == "wait") {
                let index = args
                    .iter()
                    .position(|arg| arg == "--list")
                    .ok_or_else(|| io::Error::other("missing --list"))?;
                entry["inputBytes"] = json!(fs::read(
                    args.get(index + 1)
                        .ok_or_else(|| io::Error::other("missing list path"))?
                )?);
            }
            let mut child = Command::new(program)
                .args(args)
                .current_dir(cwd)
                .env("HOME", &self.home)
                .env("USERPROFILE", &self.home)
                .env("ZODCHI_HOME", &self.zhome)
                .env("CODEX_HOME", &self.codex)
                .env(
                    "ZODCHI_CHECK_SLOT_DIR",
                    self.root
                        .join("gateway-wait-keys-first-missing")
                        .join("check-slot"),
                )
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
            if entry["timedOut"] == true {
                return Err(io::Error::other("command timed out"));
            }
            let out = String::from_utf8(out_bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let err = String::from_utf8(err_bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            entry["stdout"] = json!(out);
            entry["stderr"] = json!(err);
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
}
