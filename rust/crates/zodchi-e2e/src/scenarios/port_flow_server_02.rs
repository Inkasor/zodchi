use super::{observe, record_flow, Observations};
use crate::flow_world::{copy_flow_files, git, FlowWorld, FIXED, STUB};
use crate::harness::World;
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

const OVER_LIMIT: &str = "A user is over the unfinished-job limit.";
const POLL_INTERVAL: Duration = Duration::from_millis(25);

pub fn flow_server_missing_role(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-server-missing-role";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let roles = w.dir.join("server-roles");
        copy_flow_files(&w.checkout()?.join("roles"), &roles)?;
        fs::remove_file(roles.join("flow-patch.json"))?;
        fs::remove_file(roles.join("flow-patch.md"))?;

        let user = ServerUser::create(w, bin, &roles, true)?;
        user.with_server(w, observations, &[], |w, observations, _| {
            user.answer_write(&flow)?;
            // This client has no local fake sign-in to fall back on.
            fs::remove_file(w.codex.join("fake-auth.json"))?;
            let argv = flow_args(w, &flow, 1)?;
            let result = FlowResult::from(w.command(exe, &argv, &flow.repo)?);
            result.assert_refused_exit(w)?;
            let said = result.json.to_string();
            w.assertion(
                "the result names the missing role and that nothing was submitted".into(),
                said.contains("no role flow-patch") && said.contains("Nothing was submitted"),
            )?;
            result.assert_gate_refusal(w, &flow, observations)?;
            user.assert_no_work(w, observations)?;

            let commits = flow.commits()?.len();
            let source = fs::read_to_string(flow.repo.join("src/math.mjs"))?;
            observe(w, observations, "commitsAfterRefusal", json!(commits));
            observe(w, observations, "sourceAfterRefusal", json!(source));
            w.assertion(
                "nothing applied or committed".into(),
                commits == 0 && source == STUB,
            )
        })
    })
}

pub fn flow_server_signed_out(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-server-signed-out";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let roles = w.checkout()?.join("roles");
        let user = ServerUser::create(w, bin, &roles, false)?;
        user.with_server(w, observations, &[], |w, observations, _| {
            user.answer_write(&flow)?;
            user.answer("review 1", &FlowWorld::review("approved", vec![]))?;
            let argv = flow_args(w, &flow, 1)?;
            let result = FlowResult::from(w.command(exe, &argv, &flow.repo)?);
            result.assert_refused_exit(w)?;
            let said = result.json.to_string();
            w.assertion(
                "the result asks the person to sign in on the server (POST /v1/login)".into(),
                said.contains("not signed in")
                    && said.contains("/v1/login")
                    && said.contains("Nothing was spent"),
            )?;
            user.assert_no_work(w, observations)?;
            let commits = flow.commits()?.len();
            observe(w, observations, "commitsAfterRefusal", json!(commits));
            w.assertion("nothing committed".into(), commits == 0)?;
            result.assert_gate_refusal(w, &flow, observations)?;

            fs::write(user.codex.join("fake-auth.json"), "{}")?;
            let argv = flow_args(w, &flow, 2)?;
            let again = FlowResult::from(w.command(exe, &argv, &flow.repo)?);
            w.assertion(
                "after signing in, a new run ends approved".into(),
                again.approved(),
            )?;
            user.assert_completed_turns(w, observations)?;
            user.assert_no_token(w, &flow, observations, &again)
        })
    })
}

pub fn flow_server_busy(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-server-busy";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let roles = w.checkout()?.join("roles");
        let user = ServerUser::create(w, bin, &roles, true)?;
        user.with_server(w, observations, &["--max-user-jobs", "1"], |w, observations, server| {
            user.answer_write(&flow)?;
            user.answer("review 1", &FlowWorld::review("approved", vec![]))?;
            // A malformed record counts against the server's unfinished-job limit.
            let blocker = user.jobs_dir.join("blocker");
            fs::create_dir_all(&blocker)?;
            fs::write(blocker.join("job.json"), "{")?;

            let argv = flow_args(w, &flow, 1)?;
            let running = w.start_command(exe, &argv, &flow.repo)?;
            let release = (|| {
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    if let Some(line) = server.stderr()?.lines().find(|line| line.contains(OVER_LIMIT)) {
                        observe(w, observations, "unfinishedJobLimitRefusal", json!(line));
                        break;
                    }
                    if running.is_finished() {
                        return Err(io::Error::other(
                            "the Flow command exited before the server reported the unfinished-job limit",
                        ));
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "timed out waiting for the server to refuse a job as over the limit (429)",
                        ));
                    }
                    thread::sleep(POLL_INTERVAL);
                }
                fs::remove_dir_all(&blocker)
            })();
            // Collect the in-flight command record even when the busy checkpoint fails.
            if release.is_err() {
                if let Err(error) = server.stop() {
                    observe(w, observations, "serverCancellationError", json!(error.to_string()));
                }
            }
            let result = match running.finish(w) {
                Err(error) if crate::startup_blocked(&error) => return Err(error),
                result => result,
            };
            release?;
            let result = FlowResult::from(result?);
            w.assertion("the run ends approved".into(), result.approved())?;

            let run_id = result.run_id()?;
            let write_key = format!("flow-{run_id}-write");
            let retry_key = result.stderr.lines().find_map(|line| {
                let (_, retry) = line.split_once("busy (429); asking again for ")?;
                let (key, _) = retry.split_once(' ')?;
                Some(key)
            });
            observe(w, observations, "busyRetryKey", json!(retry_key));
            w.assertion(
                "the run said it was waiting for the busy server, for the same key".into(),
                retry_key == Some(write_key.as_str()),
            )?;
            let jobs = user.jobs()?;
            observe(w, observations, "jobsAfterApproval", json!(jobs));
            w.assertion(
                "one job per step: the write job under its first key".into(),
                jobs == [format!("flow-{run_id}-review-1"), write_key],
            )?;
            user.assert_completed_turns(w, observations)?;
            let events = FlowWorld::journal(&w.zhome.join("flows").join(run_id).join("events.jsonl"))?;
            let intents = events
                .iter()
                .filter(|event| event["kind"] == "intent" && event["step"] == "write")
                .count();
            observe(w, observations, "writeIntentCount", json!(intents));
            w.assertion("one intent for the write step".into(), intents == 1)?;
            user.assert_no_token(w, &flow, observations, &result)
        })
    })
}

fn flow_args(w: &World, flow: &FlowWorld, invocation: u32) -> io::Result<Vec<String>> {
    let file = w.dir.join(format!(
        "args-00000000-0000-4000-8000-{invocation:012}.json"
    ));
    flow.args(&file, &json!({}))?;
    Ok(vec![
        "flow".into(),
        "code-package".into(),
        "--args".into(),
        file.to_string_lossy().into_owned(),
    ])
}

struct FlowResult {
    code: i32,
    stdout: String,
    stderr: String,
    json: Value,
}

impl From<(i32, String, String)> for FlowResult {
    fn from((code, stdout, stderr): (i32, String, String)) -> Self {
        let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
        Self {
            code,
            stdout,
            stderr,
            json,
        }
    }
}

impl FlowResult {
    fn assert_refused_exit(&self, w: &mut World) -> io::Result<()> {
        let approved = match &self.json["approved"] {
            Value::Null | Value::Bool(false) => false,
            Value::Number(number) => number.as_f64() != Some(0.0),
            Value::String(text) => !text.is_empty(),
            _ => true,
        };
        w.assertion(
            "the run is not approved, exit 2".into(),
            self.code == 2 && !approved,
        )
    }

    fn assert_gate_refusal(
        &self,
        w: &mut World,
        flow: &FlowWorld,
        observations: &mut Observations,
    ) -> io::Result<()> {
        let claim = flow.claim()?;
        observe(w, observations, "claimAfterRefusal", json!(claim));
        w.assertion(
            "refused by the gate, before any claim".into(),
            self.json["refused"].is_string() && self.json.get("runId").is_none() && claim.is_none(),
        )
    }

    fn approved(&self) -> bool {
        self.code == 0 && self.json["verdict"] == "approved"
    }

    fn run_id(&self) -> io::Result<&str> {
        path_component(&self.json, "runId")
    }
}

fn path_component<'a>(json: &'a Value, field: &str) -> io::Result<&'a str> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, format!("invalid {field}"));
    let text = json[field].as_str().ok_or_else(invalid)?;
    let mut components = Path::new(text).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) if name == std::ffi::OsStr::new(text) => Ok(text),
        _ => Err(invalid()),
    }
}

struct ServerUser {
    exe: PathBuf,
    cwd: PathBuf,
    data: PathBuf,
    roles: PathBuf,
    codex: PathBuf,
    token: String,
    jobs_dir: PathBuf,
}

impl ServerUser {
    fn create(w: &mut World, bin: &Path, roles: &Path, signed_in: bool) -> io::Result<Self> {
        let exe = bin.join(if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        });
        let cwd = env::current_dir()?;
        let data = w.dir.join("server-data");
        let argv = vec![
            "user".into(),
            "add".into(),
            "Flow user".into(),
            "--data".into(),
            data.to_string_lossy().into_owned(),
        ];
        let (code, stdout, _) = w.command_with_env(
            &exe,
            &argv,
            &cwd,
            &[("ZODCHI_ROLES", &roles.to_string_lossy())],
        )?;
        let user = serde_json::from_str(&stdout).unwrap_or(Value::Null);
        w.assertion(
            "zodchi-server user add succeeds".into(),
            code == 0 && user.is_object(),
        )?;
        let id = path_component(&user, "id")?;
        let token = user["token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing fixture user token")
            })?;
        let user_dir = data.join("users").join(id);
        let codex = user_dir.join("codex-home");
        if signed_in {
            fs::write(codex.join("fake-auth.json"), "{}")?;
        }
        Ok(Self {
            exe,
            cwd,
            data,
            roles: roles.to_owned(),
            codex,
            token: token.to_owned(),
            jobs_dir: user_dir.join("jobs"),
        })
    }

    fn with_server(
        &self,
        w: &mut World,
        observations: &mut Observations,
        extra: &[&str],
        run: impl FnOnce(&mut World, &mut Observations, &mut LiveServer) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut argv = vec![
            "serve".into(),
            "--listen".into(),
            "127.0.0.1:0".into(),
            "--data".into(),
            self.data.to_string_lossy().into_owned(),
        ];
        argv.extend(extra.iter().map(|arg| (*arg).to_owned()));
        let mut trace =
            json!({"program": self.exe, "argv": argv, "cwd": self.cwd, "roles": self.roles});
        observe(w, observations, "serverStarting", trace.clone());
        let mut server = match LiveServer::spawn(w, self, &argv) {
            Ok(server) => server,
            Err(error) => {
                trace["error"] = json!(error.to_string());
                observe(w, observations, "serverSpawnFailed", trace);
                return Err(error);
            }
        };
        let result = (|| {
            let address = server.wait_for_address().map_err(|error| {
                trace["readinessError"] = json!(error.to_string());
                trace["timedOut"] = json!(error.kind() == io::ErrorKind::TimedOut);
                error
            })?;
            observe(w, observations, "serverListening", json!(address));
            let token_file = w.dir.join("flow-token");
            fs::write(&token_file, format!("{}\n", self.token))?;
            fs::write(
                w.zhome.join("flow.json"),
                serde_json::to_vec(
                    &json!({"server": format!("http://{address}"), "tokenFile": token_file}),
                )?,
            )?;
            run(w, observations, &mut server)
        })();
        let status = server.stop();
        if let Ok(status) = &status {
            trace["code"] = json!(status.code());
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                trace["signal"] = json!(status.signal());
            }
        } else if let Err(error) = &status {
            trace["cleanupError"] = json!(error.to_string());
        }
        trace["stdoutBytes"] = json!(fs::read(&server.stdout)?);
        trace["stderrBytes"] = json!(fs::read(&server.stderr)?);
        observe(w, observations, "serverStopped", trace);
        result.and(status.map(|_| ()))
    }

    fn answer(&self, step: &str, answer: &Value) -> io::Result<()> {
        let dir = self.codex.join("fake-flow");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join(format!("{}.json", step.replace(' ', "-"))),
            serde_json::to_vec(answer)?,
        )
    }

    fn answer_write(&self, flow: &FlowWorld) -> io::Result<()> {
        self.answer(
            "write",
            &FlowWorld::patch(
                vec![flow.modify_from("src/math.mjs", STUB, FIXED)?],
                "clamp keeps x in range",
            ),
        )
    }

    fn jobs(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(&self.jobs_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        let mut jobs = Vec::new();
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') {
                jobs.push(name);
            }
        }
        jobs.sort();
        Ok(jobs)
    }

    fn steps(&self) -> io::Result<Vec<Value>> {
        Ok(FlowWorld::journal(&self.codex.join("fake-turns.jsonl"))?
            .into_iter()
            .map(|turn| turn["step"].clone())
            .collect())
    }

    fn assert_no_work(&self, w: &mut World, observations: &mut Observations) -> io::Result<()> {
        let jobs = self.jobs()?;
        let steps = self.steps()?;
        observe(w, observations, "jobsAfterRefusal", json!(jobs));
        observe(w, observations, "stepsAfterRefusal", json!(steps));
        w.assertion(
            "no job on the server and no model turn".into(),
            jobs.is_empty() && steps.is_empty(),
        )
    }

    fn assert_completed_turns(
        &self,
        w: &mut World,
        observations: &mut Observations,
    ) -> io::Result<()> {
        let steps = self.steps()?;
        observe(w, observations, "stepsAfterApproval", json!(steps));
        w.assertion(
            "each model turn ran once".into(),
            steps == [json!("write"), json!("review 1")],
        )
    }

    fn assert_no_token(
        &self,
        w: &mut World,
        flow: &FlowWorld,
        observations: &mut Observations,
        result: &FlowResult,
    ) -> io::Result<()> {
        let run = w.zhome.join("flows").join(result.run_id()?);
        let mut leaks = Vec::new();
        collect_token_leaks(&run, Path::new(""), &self.token, &mut leaks)?;
        leaks.sort();
        observe(w, observations, "journalTokenLeaks", json!(leaks));
        w.assertion(
            "the token is in no file of the journal".into(),
            leaks.is_empty(),
        )?;

        let token = self.token.as_str();
        let output_leak = result.stdout.contains(token) || result.stderr.contains(token);
        observe(w, observations, "outputTokenLeak", json!(output_leak));
        w.assertion("the token is in no output of the run".into(), !output_leak)?;

        let commit_leak = git(&flow.repo, &["log", "-p", "--all"])?.contains(token);
        observe(w, observations, "commitTokenLeak", json!(commit_leak));
        w.assertion("the token is in no commit".into(), !commit_leak)
    }
}

fn collect_token_leaks(
    root: &Path,
    relative: &Path,
    token: &str,
    leaks: &mut Vec<PathBuf>,
) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_token_leaks(root, &path, token, leaks)?;
        } else if kind.is_file()
            && String::from_utf8_lossy(&fs::read(entry.path())?).contains(token)
        {
            leaks.push(path);
        }
    }
    Ok(())
}

struct LiveServer {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
}

impl LiveServer {
    fn spawn(w: &World, user: &ServerUser, argv: &[String]) -> io::Result<Self> {
        // World records finite commands. Serve stays alive for the fixture and is reaped on every exit path.
        let stdout = w.dir.join("server.stdout");
        let stderr = w.dir.join("server.log");
        let child = Command::new(&user.exe)
            .args(argv)
            .current_dir(&user.cwd)
            .env("HOME", &w.home)
            .env("USERPROFILE", &w.home)
            .env("ZODCHI_HOME", &w.zhome)
            .env("CODEX_HOME", &w.codex)
            .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
            .env(
                "ZODCHI_CODEX_BIN",
                w.checkout()?.join("scripts/e2e/fake-codex-flow.mjs"),
            )
            .env("ZODCHI_ROLES", &user.roles)
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_FLOW_CUT")
            .stdin(Stdio::null())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()?;
        Ok(Self {
            child,
            stdout,
            stderr,
        })
    }

    fn wait_for_address(&mut self) -> io::Result<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let stdout = fs::read_to_string(&self.stdout)?;
            if let Some((_, report)) = stdout.split_once("listening on http://") {
                if let Some(address) = report.split_whitespace().next() {
                    if address
                        .parse::<std::net::SocketAddr>()
                        .is_ok_and(|addr| addr.ip().is_loopback())
                    {
                        return Ok(address.to_owned());
                    }
                }
            }
            if let Some(status) = self.child.try_wait()? {
                if status.code() == Some(-1073741502) {
                    return Err(io::Error::other("zodchi-server: STATUS_DLL_INIT_FAILED"));
                }
                return Err(io::Error::other(format!(
                    "zodchi-server exited before it listened ({status}): {}",
                    self.stderr()?,
                )));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the server announced no address in 30 s",
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn stderr(&self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(&fs::read(&self.stderr)?).into_owned())
    }

    fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            return Ok(status);
        }
        self.child.kill()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "zodchi-server did not exit within 10 s of being killed",
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}
