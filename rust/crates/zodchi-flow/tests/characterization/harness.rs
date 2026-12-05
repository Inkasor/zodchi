use super::*;

pub(super) fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

impl World {
    pub(super) fn new() -> Self {
        // Workspace audit requires its output to be outside every Git checkout.
        let dir = temp_root().join(format!("zodchi-split-{}", new_run_id()));
        let home = dir.join("zodchi");
        let codex = dir.join("codex");
        let repo = dir.join("repo");
        for path in [&home, &codex, &repo, &dir.join("home"), &dir.join("tmp")] {
            fs::create_dir_all(path).unwrap();
        }
        let world = Self {
            dir,
            repo,
            home,
            codex,
        };
        fs::write(world.codex.join("fake-auth.json"), "{}").unwrap();
        world.git(&["init", "-q", "-b", "fixture"]);
        world.put("repo/.gitignore", ".agent-tmp/\n");
        world.put("repo/src/math.mjs", STUB);
        world.put(
            "brief.md",
            "# Clamp\n\nKeep the value within the given limits.\n",
        );
        world.git(&["add", "."]);
        world.git(&["commit", "-qm", "Fixture base"]);
        world
    }

    pub(super) fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.dir.join("home"))
            .env("USERPROFILE", self.dir.join("home"))
            .env("ZODCHI_HOME", &self.home)
            .env("CODEX_HOME", &self.codex)
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_FIXTURE_VIDEO_TRACE", self.dir.join("video.log"))
            .env("ZODCHI_FIXTURE_VIDEO_FRAME", self.dir.join("frame.png"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Flow fixture")
            .env("GIT_AUTHOR_EMAIL", concat!("fixture", "@", "example.test"))
            .env("GIT_COMMITTER_NAME", "Flow fixture")
            .env(
                "GIT_COMMITTER_EMAIL",
                concat!("fixture", "@", "example.test"),
            )
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .env("TMPDIR", self.dir.join("tmp"))
            .env("TEMP", self.dir.join("tmp"))
            .env("TMP", self.dir.join("tmp"));
        for key in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "ZODCHI_FLOW_CUT",
            "ZODCHI_DENYLIST",
            "ZODCHI_CLAUDE_BIN",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_GLOBAL",
            "GIT_TRACE2_EVENT",
        ] {
            command.env_remove(key);
        }
        command
    }

    pub(super) fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    pub(super) fn put(&self, path: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let file = self.dir.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, bytes).unwrap();
        file
    }

    pub(super) fn write(&self, path: &str, value: &Value) -> PathBuf {
        self.put(path, serde_json::to_vec_pretty(value).unwrap())
    }

    pub(super) fn answer(&self, step: &str, answer: Value) {
        self.write(
            &format!("codex/fake-flow/{}.json", step.replace(' ', "-")),
            &answer,
        );
    }

    pub(super) fn flow(&self, args: &[&str]) -> Reply {
        self.flow_env(args, &[])
    }

    pub(super) fn flow_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Reply {
        Reply::new(args, self.flow_output(args, extra), true)
    }

    pub(super) fn flow_text(&self, args: &[&str]) -> Reply {
        Reply::new(args, self.flow_output(args, &[]), false)
    }

    pub(super) fn flow_output(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let binaries = binaries();
        let key = new_run_id();
        let stdout = self.dir.join(format!("{key}.out"));
        let stderr = self.dir.join(format!("{key}.err"));
        let mut child = self
            .command(&binaries.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &binaries.flow_codex)
            .envs(extra.iter().copied())
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!(
                    "flow {args:?} timed out: {}",
                    fs::read_to_string(stderr).unwrap()
                );
            }
            thread::sleep(Duration::from_millis(15));
        };
        Output {
            status,
            stdout: fs::read(stdout).unwrap(),
            stderr: fs::read(stderr).unwrap(),
        }
    }

    pub(super) fn start(&self, workflow: &str, args: &Value, cut: Option<&str>) -> Reply {
        let file = self.write("start.json", args);
        let args = [workflow, "--args", file.to_str().unwrap()];
        match cut {
            Some(point) => self.flow_env(&args, &[("ZODCHI_FLOW_CUT", point)]),
            None => self.flow(&args),
        }
    }

    pub(super) fn runs(&self, workflow: &str) -> Vec<String> {
        fs::read_dir(self.home.join("flows"))
            .into_iter()
            .flatten()
            .map(|row| row.unwrap())
            .filter_map(|row| {
                let run = read_json(&row.path().join("run.json"));
                (run["workflow"] == workflow).then(|| row.file_name().into_string().unwrap())
            })
            .collect()
    }

    pub(super) fn run(&self, id: &str) -> PathBuf {
        self.home.join("flows").join(id)
    }

    pub(super) fn one_run(&self, workflow: &str) -> String {
        let ids = self.runs(workflow);
        assert_eq!(ids.len(), 1, "expected one {workflow} run");
        ids[0].clone()
    }

    pub(super) fn tool(&self, source: &Path, name: &str) -> PathBuf {
        let exe = self.dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        let output = Command::new("rustc")
            .args(["--edition=2021"])
            .arg(source)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fixture tool: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        exe
    }

    pub(super) fn steps(&self) -> Vec<String> {
        let file = self.codex.join("fake-turns.jsonl");
        if !file.is_file() {
            return Vec::new();
        }
        jsonl(&file)
            .iter()
            .map(|row| row["step"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Reply {
    pub(super) fn new(args: &[&str], output: Output, expect_json: bool) -> Self {
        let out = String::from_utf8(output.stdout).unwrap();
        let err = String::from_utf8_lossy(&output.stderr).into_owned();
        let code = output.status.code().unwrap_or(-1);
        assert_ne!(
            code as u32, 0xc0000142,
            "flow {args:?}: STATUS_DLL_INIT_FAILED ({code})"
        );
        let result = if !expect_json || out.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&out).unwrap()
        };
        Self {
            code,
            result,
            err,
            out,
        }
    }

    pub(super) fn code(&self, expected: i32) -> &Self {
        assert_eq!(self.code, expected, "{self:?}");
        self
    }

    pub(super) fn wrong(&self, message: &str) {
        self.code(1);
        assert!(
            self.out.is_empty() && self.err.contains(message),
            "{self:?}"
        );
    }
}

pub(super) fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        .unwrap()
}

pub(super) fn jsonl(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The system temp folder without its own links (macOS keeps it under the /var link).
pub(super) fn temp_root() -> PathBuf {
    let base = env::temp_dir();
    #[cfg(unix)]
    let base = base.canonicalize().unwrap();
    base
}
