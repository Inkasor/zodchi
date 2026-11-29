use super::{observe, Observations};
use crate::harness::World;
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(25);
const SHORT_WAIT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const REAP_TIMEOUT: Duration = Duration::from_secs(10);

pub fn server_sign_in(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(bin, out, scratch, "server-sign-in", sign_in)
}

pub fn server_threads(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(bin, out, scratch, "server-threads", threads)
}

pub fn server_stop(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    return record(bin, out, scratch, "server-stop", stop);

    #[cfg(not(unix))]
    {
        let _ = bin;
        write_record(
            out,
            "server-stop",
            json!({
                "scenario": "server-stop", "root": scratch, "commands": [],
                "assertions": [], "observations": [], "verdict": "skip",
                "reason": "POSIX signals and processes only",
            }),
        )
    }
}

fn sign_in(c: &mut Case) -> io::Result<()> {
    let late = c.user("Late", false)?;
    let early = c.user("Early", false)?;
    let never = c.user("Never", false)?;
    fs::write(early.home.join("fake-login-mode"), "early")?;
    fs::write(never.home.join("fake-login-mode"), "never")?;
    let server = c.serve(&[])?;
    let initial = c.call(
        server,
        "lateInitialLogin",
        "GET",
        "/v1/login",
        Some(&late),
        None,
    )?;
    c.check("not signed in: none", initial.json["status"] == "none")?;
    for (name, user) in [("late", &late), ("early", &early)] {
        let started = c.call(
            server,
            &format!("{name}StartLogin"),
            "POST",
            "/v1/login",
            Some(user),
            None,
        )?;
        c.check(
            "a device code is handed out",
            started.status == 200
                && started.json["status"] == "pending"
                && started.json["userCode"] == "ABCD-1234",
        )?;
        until("the sign-in is connected", SHORT_WAIT, || {
            let state = c.call(
                server,
                &format!("{name}LoginPoll"),
                "GET",
                "/v1/login",
                Some(user),
                None,
            )?;
            Ok((state.json["status"] == "connected" && state.json["plan"] == "plus").then_some(()))
        })?;
    }

    let first = c.call(
        server,
        "neverStartLogin",
        "POST",
        "/v1/login",
        Some(&never),
        None,
    )?;
    let second = c.call(
        server,
        "neverRepeatLogin",
        "POST",
        "/v1/login",
        Some(&never),
        None,
    )?;
    let login_id = first.json["loginId"].as_str();
    c.check(
        "one open sign-in per user",
        first.json["status"] == "pending"
            && login_id.is_some()
            && second.json["loginId"] == first.json["loginId"],
    )?;
    let pending = c.call(
        server,
        "neverPending",
        "GET",
        "/v1/login",
        Some(&never),
        None,
    )?;
    c.check("it stays pending", pending.json["status"] == "pending")?;
    let cancelled = c.call(
        server,
        "neverCancel",
        "DELETE",
        "/v1/login",
        Some(&never),
        None,
    )?;
    c.check("DELETE cancels it", cancelled.json["status"] == "none")?;
    let cancelled_id = c.read_file(
        "neverCancelledLoginId",
        &never.home.join("fake-login-cancelled"),
    )?;
    c.check(
        "the cancel reached Codex with its loginId",
        Some(cancelled_id.as_str()) == login_id,
    )?;

    let logout = c.call(
        server,
        "lateLogout",
        "DELETE",
        "/v1/login",
        Some(&late),
        None,
    )?;
    c.check("Late signs out", logout.status == 200)?;
    let signed_out = c.call(
        server,
        "lateAfterLogout",
        "GET",
        "/v1/login",
        Some(&late),
        None,
    )?;
    c.check("Late is signed out", signed_out.json["status"] == "none")?;
    let connected = c.call(
        server,
        "earlyAfterLateLogout",
        "GET",
        "/v1/login",
        Some(&early),
        None,
    )?;
    c.check(
        "Early is still signed in",
        connected.json["status"] == "connected",
    )?;
    let account = c.call(
        server,
        "earlyAccount",
        "GET",
        "/v1/account",
        Some(&early),
        None,
    )?;
    c.check(
        "the account route shows the caller's own account",
        account.status == 200
            && account.json["connected"] == true
            && account.json["accounts"]
                .as_array()
                .is_some_and(|accounts| accounts.len() == 1)
            && account.json["name"].as_str() == Some(early.id.as_str()),
    )?;
    c.check(
        "and no server path",
        account.json.get("codexHome").is_none(),
    )?;
    c.submit(
        server,
        &early,
        "e1",
        "after sign-in",
        "a signed-in user's job",
    )?;
    let job = c.finished(server, &early, "e1")?;
    c.check(
        "runs on the subscription it signed in",
        job["status"] == "succeeded",
    )
}

fn threads(c: &mut Case) -> io::Result<()> {
    let anna = c.user("Anna", true)?;
    let exe = c.exe.clone();
    for n in ["1", "0"] {
        let argv = c.data_args(&["serve", "--threads", n, "--listen", "127.0.0.1:0"]);
        let refused = c.run_command(&exe, &argv, true, ChildWait::Deadline(SHORT_WAIT))?;
        c.check(
            &format!("--threads {n} is refused and nothing listens"),
            refused.status.code() != Some(0)
                && refused.stderr.contains("--threads is at least 2")
                && refused.stdout.trim().is_empty(),
        )?;
    }
    let server = c.serve(&["--threads", "2"])?;
    let release = anna.home.join("fake-release-p1");
    c.releases.push(release.clone());
    c.submit(server, &anna, "poll-1", "poll HOLD:p1", "a held job")?;
    let entered = anna.home.join("fake-entered-p1");
    until("the job entered the fake", SHORT_WAIT, || {
        Ok(entered.try_exists()?.then_some(()))
    })?;
    c.read_file("heldJobEntered", &entered)?;

    let start_poll = |c: &mut Case| {
        c.start_request(
            server,
            "longPoll",
            "GET",
            "/v1/jobs/poll-1?waitSec=30",
            Some(&anna),
            None,
        )
    };
    let mut poll = start_poll(c)?;
    until("the server admitted the long poll", SHORT_WAIT, || {
        if c.settled(poll) {
            c.finish_request(poll)?;
            poll = start_poll(c)?;
            return Ok(None);
        }
        let sent = Instant::now();
        let probe = c.call(
            server,
            "pollProbe",
            "GET",
            "/v1/jobs/poll-1?waitSec=1",
            Some(&anna),
            None,
        )?;
        let elapsed = sent.elapsed();
        let settled = c.settled(poll);
        c.observe(
            "pollProbeTiming",
            json!({"elapsedMs": elapsed.as_millis(), "longPollSettled": settled}),
        );
        Ok((probe.status == 200
            && probe.json["job"]["status"] == "running"
            && elapsed < Duration::from_secs(1)
            && !settled)
            .then_some(()))
    })?;
    let settled = c.settled(poll);
    c.observe("longPollSettledBeforeHealth", json!(settled));
    c.check("the long poll is still waiting", !settled)?;
    let started = Instant::now();
    for _ in 0..5 {
        let health = c.call(server, "healthDuringPoll", "GET", "/health", None, None)?;
        c.check("/health answers during the poll", health.status == 200)?;
    }
    let elapsed = started.elapsed();
    c.observe("healthElapsedMs", json!(elapsed.as_millis()));
    c.check(
        "/health did not wait behind the poll",
        elapsed < Duration::from_secs(3),
    )?;
    let settled = c.settled(poll);
    c.observe("longPollSettledAfterHealth", json!(settled));
    c.check(
        "the long poll was still waiting through every /health",
        !settled,
    )?;
    c.release("heldJobReleased", &release)?;
    let polled = c.finish_request(poll)?;
    c.check(
        "the poll ends with the final status",
        polled.status == 200 && polled.json["job"]["status"] == "succeeded",
    )
}

#[cfg(unix)]
fn stop(c: &mut Case) -> io::Result<()> {
    let anna = c.user("Anna", true)?;
    let slow = c.user("Slow", false)?;
    fs::write(slow.home.join("fake-login-mode"), "held")?;
    let release = slow.home.join("fake-login-release");
    c.releases.push(release.clone());
    let server = c.serve(&[])?;
    c.submit(server, &anna, "reap-1", "hello", "a job")?;
    let done = c.finished(server, &anna, "reap-1")?;
    let worker_pid = positive_pid(&done["workerPid"])?;
    let ps = [
        "-o".into(),
        "stat=".into(),
        "-p".into(),
        worker_pid.to_string(),
    ];
    until(
        "the worker was reaped (no zombie)",
        Duration::from_secs(20),
        || {
            let probe = c.run_command(Path::new("ps"), &ps, false, ChildWait::Exit)?;
            Ok(probe.stdout.trim().is_empty().then_some(()))
        },
    )?;
    let running = c.servers[server.index].child.try_wait()?.is_none();
    c.observe("runningAfterWorkerReaped", json!(running));
    c.check("the server runs on", running)?;

    let in_flight = c.start_request(
        server,
        "heldLoginStart",
        "POST",
        "/v1/login",
        Some(&slow),
        None,
    )?;
    let started = slow.home.join("fake-login-started");
    until("the sign-in start reached Codex", SHORT_WAIT, || {
        Ok(started.try_exists()?.then_some(()))
    })?;
    let login_id = c.read_file("heldLoginId", &started)?;
    let digits = login_id.strip_prefix("login-").unwrap_or("");
    c.check(
        "the start names its loginId",
        !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
    )?;
    let app_pid: i32 = digits.parse().map_err(io::Error::other)?;
    if app_pid <= 0 {
        return Err(io::Error::other(
            "loginId does not name a positive process ID",
        ));
    }
    let pid = i32::try_from(c.servers[server.index].child.id()).map_err(io::Error::other)?;
    send_signal(pid, 15)?;
    c.observe("serverSignal", json!({"signal": "SIGTERM", "pid": pid}));
    let stderr = until(
        "the server is stopping while the start is held",
        SHORT_WAIT,
        || {
            let bytes = fs::read(&c.servers[server.index].stderr)?;
            let stderr = String::from_utf8_lossy(&bytes).into_owned();
            Ok(stderr.contains("zodchi-server: stopping").then_some(stderr))
        },
    )?;
    c.observe("stoppingWhileLoginHeld", json!(stderr));
    let cancelled_path = slow.home.join("fake-login-cancelled");
    let cancelled_early = cancelled_path.try_exists()?;
    c.observe("cancelMarkerBeforeRelease", json!(cancelled_early));
    c.check(
        "nothing was cancelled before the start was answered",
        !cancelled_early,
    )?;
    c.release("heldLoginReleased", &release)?;
    let answered = c.finish_request(in_flight)?;
    c.check(
        "the request in flight is answered",
        answered.status == 200 && answered.text.contains(&login_id),
    )?;
    let ended = c.servers[server.index].finish(&mut c.w, ChildWait::Exit)?;
    c.observe("serverExitAfterSigterm", json!(ended.status.code()));
    c.check(
        "the server exits 0 on SIGTERM",
        ended.status.code() == Some(0),
    )?;
    let cancelled = c.read_file("heldLoginCancelledId", &cancelled_path)?;
    c.check(
        "the sign-in was cancelled with its own loginId",
        cancelled == login_id,
    )?;
    let alive = match send_signal(app_pid, 0) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => true,
        Err(error) if error.raw_os_error() == Some(3) => false, // ESRCH on the supported POSIX hosts.
        Err(error) => return Err(error),
    };
    c.observe(
        "appServerAfterShutdown",
        json!({"pid": app_pid, "alive": alive}),
    );
    c.check("its app-server is gone", !alive)?;
    let next = c.serve(&[])?;
    let health = c.call(next, "replacementHealth", "GET", "/health", None, None)?;
    c.check(
        "the lock is free: a new server starts",
        health.status == 200,
    )
}

#[cfg(unix)]
fn positive_pid(value: &Value) -> io::Result<i32> {
    value
        .as_i64()
        .and_then(|pid| i32::try_from(pid).ok())
        .filter(|pid| *pid > 0)
        .ok_or_else(|| io::Error::other("job did not report a positive workerPid"))
}

#[cfg(unix)]
fn send_signal(pid: i32, signal: i32) -> io::Result<()> {
    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    // The caller supplies a positive PID from the fixture or its owned server child.
    if unsafe { kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn record(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: fn(&mut Case) -> io::Result<()>,
) -> io::Result<()> {
    let mut observations = Vec::new();
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, id) {
        Ok(w) => {
            let mut c = Case {
                w,
                exe: PathBuf::new(),
                cwd: PathBuf::new(),
                fake: PathBuf::new(),
                servers: Vec::new(),
                requests: Vec::new(),
                releases: Vec::new(),
                observations: Vec::new(),
            };
            let result = c.prepare(bin, id).and_then(|()| run(&mut c));
            let cleanup = c.cleanup();
            observations = c.observations;
            (
                result.and(cleanup),
                Some(c.w.root),
                c.w.commands,
                c.w.assertions,
            )
        }
        Err(error) => (
            Err(error),
            scratch.map(Path::to_path_buf),
            Vec::new(),
            Vec::new(),
        ),
    };
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error) if crate::startup_blocked(error) => "blocked",
        Err(_) => "fail",
    };
    let mut raw = json!({"scenario": id, "root": root, "commands": commands, "assertions": assertions,
        "observations": observations, "verdict": verdict});
    if let Err(error) = &result {
        raw["error"] = json!(error.to_string());
    }
    write_record(out, id, raw)?;
    result
}

fn write_record(out: &Path, id: &str, raw: Value) -> io::Result<()> {
    fs::create_dir_all(out)?;
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&raw)?,
    )
}

fn until<T>(
    what: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(result) = probe()? {
            return Ok(result);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {what}"),
            ));
        }
        thread::sleep(INTERVAL);
    }
}

struct User {
    id: String,
    token: String,
    home: PathBuf,
}

#[derive(Clone, Copy)]
struct Server {
    index: usize,
    address: SocketAddr,
}

struct Case {
    w: World,
    exe: PathBuf,
    cwd: PathBuf,
    fake: PathBuf,
    servers: Vec<Captured>,
    requests: Vec<Option<PendingRequest>>,
    releases: Vec<PathBuf>,
    observations: Observations,
}

impl Case {
    fn prepare(&mut self, bin: &Path, scenario: &str) -> io::Result<()> {
        self.cwd = env::current_dir()?;
        let bin = self.cwd.join(bin);
        let name = if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        };
        self.exe = bin.join(name);
        if cfg!(windows) {
            // Detached workers use the server executable. Keep their handles off the supplied build.
            let stage = self.w.root.join("bin");
            fs::create_dir(&stage)?;
            let copy = stage.join(name);
            fs::copy(&self.exe, &copy)?;
            self.exe = copy;
        }
        let native = bin.join(if cfg!(windows) {
            "zodchi-e2e-fake-codex.exe"
        } else {
            "zodchi-e2e-fake-codex"
        });
        // The native fake covers held turns. Login start, cancel and logout still use the shared
        // protocol fixture, also available in installations that ship only the harness and product binaries.
        self.fake = if scenario == "server-threads" && native.is_file() {
            native
        } else {
            self.w.checkout()?.join("scripts/e2e/fake-codex.mjs")
        };
        Ok(())
    }

    fn check(&mut self, name: &str, passed: bool) -> io::Result<()> {
        self.w.assertion(name.into(), passed)
    }

    fn observe(&mut self, name: &str, value: Value) {
        observe(&self.w, &mut self.observations, name, value);
    }

    fn read_file(&mut self, name: &str, path: &Path) -> io::Result<String> {
        let read = fs::read(path);
        self.observe(
            name,
            match &read {
                Ok(bytes) => json!({"path": path, "bytes": bytes}),
                Err(error) => json!({"path": path, "error": error.to_string()}),
            },
        );
        String::from_utf8(read?).map_err(io::Error::other)
    }

    fn release(&mut self, name: &str, path: &Path) -> io::Result<()> {
        fs::write(path, b"")?;
        self.read_file(name, path)?;
        Ok(())
    }

    fn data_args(&self, args: &[&str]) -> Vec<String> {
        let mut argv: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        argv.extend([
            "--data".into(),
            self.w.dir.join("data").to_string_lossy().into_owned(),
        ]);
        argv
    }

    fn command(&self, program: &Path, argv: &[String], fixture_env: bool) -> Command {
        let mut command = Command::new(program);
        command
            .args(argv)
            .current_dir(&self.cwd)
            .stdin(Stdio::null());
        if fixture_env {
            command
                .env("HOME", &self.w.home)
                .env("USERPROFILE", &self.w.home)
                .env("ZODCHI_HOME", &self.w.zhome)
                .env("CODEX_HOME", &self.w.codex)
                .env("ZODCHI_ROLES", &self.w.roles)
                .env("ZODCHI_CODEX_BIN", &self.fake)
                .env("ZODCHI_CHECK_SLOT_DIR", self.w.dir.join("check-slot"))
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        command
    }

    fn run_command(
        &mut self,
        program: &Path,
        argv: &[String],
        fixture_env: bool,
        wait: ChildWait,
    ) -> io::Result<CapturedOutput> {
        let command = self.command(program, argv, fixture_env);
        Captured::spawn(&mut self.w, command)?.finish(&mut self.w, wait)
    }

    fn user(&mut self, name: &str, signed_in: bool) -> io::Result<User> {
        let argv = self.data_args(&["user", "add", name]);
        let exe = self.exe.clone();
        let added = self.run_command(&exe, &argv, true, ChildWait::Deadline(REQUEST_TIMEOUT))?;
        let value = serde_json::from_str::<Value>(&added.stdout).unwrap_or(Value::Null);
        self.check(
            "zodchi-server user add succeeds",
            added.status.code() == Some(0) && value.is_object(),
        )?;
        let id = value["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .ok_or_else(|| io::Error::other("user add did not return a safe user ID"))?
            .to_owned();
        let token = value["token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| io::Error::other("user add did not return a token"))?
            .to_owned();
        let home = self
            .w
            .dir
            .join("data")
            .join("users")
            .join(&id)
            .join("codex-home");
        if signed_in {
            fs::write(home.join("fake-auth.json"), "{}")?;
        }
        Ok(User { id, token, home })
    }

    fn serve(&mut self, extra: &[&str]) -> io::Result<Server> {
        let mut argv = self.data_args(&["serve", "--listen", "127.0.0.1:0"]);
        argv.extend(extra.iter().map(|s| (*s).to_owned()));
        let command = self.command(&self.exe, &argv, true);
        let child = Captured::spawn(&mut self.w, command)?;
        let index = self.servers.len();
        self.servers.push(child);
        let child = &mut self.servers[index];
        let address = until("the server to announce its address", SHORT_WAIT, || {
            let bytes = fs::read(&child.stdout)?;
            let stdout = String::from_utf8_lossy(&bytes);
            if let Some((_, line)) = stdout.split_once("http://") {
                if let Some(end) = line.find(char::is_whitespace) {
                    let address: SocketAddr = line[..end].parse().map_err(io::Error::other)?;
                    if !address.ip().is_loopback() || address.port() == 0 {
                        return Err(io::Error::other(
                            "server announced an invalid loopback address",
                        ));
                    }
                    return Ok(Some(address));
                }
            }
            if let Some(status) = child.child.try_wait()? {
                check_startup(status)?;
                let bytes = fs::read(&child.stderr)?;
                let stderr = String::from_utf8_lossy(&bytes);
                return Err(io::Error::other(format!(
                    "server exited before listening ({status}): {stderr}"
                )));
            }
            Ok(None)
        })?;
        let pid = child.child.id();
        self.observe(
            "serverListening",
            json!({"address": address.to_string(), "pid": pid}),
        );
        Ok(Server { index, address })
    }

    fn start_request(
        &mut self,
        server: Server,
        name: &str,
        method: &str,
        route: &str,
        user: Option<&User>,
        body: Option<Value>,
    ) -> io::Result<usize> {
        let payload = body.as_ref().map(serde_json::to_vec).transpose()?;
        let index = self.requests.len();
        self.observe(name, json!({
            "phase": "request", "request": index,
            "server": server.index, "method": method, "route": route, "user": user.map(|u| &u.id),
            "requestBytes": payload,
        }));
        let method = method.to_owned();
        let route = route.to_owned();
        let token = user.map(|u| u.token.clone());
        let thread = thread::Builder::new().spawn(move || {
            request(
                server.address,
                &method,
                &route,
                token.as_deref(),
                payload.as_deref(),
            )
        });
        match thread {
            Ok(thread) => self.requests.push(Some(PendingRequest {
                name: name.to_owned(),
                thread,
            })),
            Err(error) => {
                self.observe(
                    name,
                    json!({"phase": "response", "request": index, "error": error.to_string()}),
                );
                return Err(error);
            }
        }
        Ok(index)
    }

    fn settled(&self, index: usize) -> bool {
        self.requests[index]
            .as_ref()
            .is_none_or(|request| request.thread.is_finished())
    }

    fn finish_request(&mut self, index: usize) -> io::Result<Reply> {
        let pending = self.requests[index]
            .take()
            .expect("request is still pending capture");
        let result = pending
            .thread
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("HTTP request thread panicked")));
        self.observe(&pending.name, match &result {
            Ok(reply) => json!({"phase": "response", "request": index, "status": reply.status,
                "contentType": reply.content_type, "bodyBytes": reply.bytes, "text": reply.text, "json": reply.json}),
            Err(error) => json!({"phase": "response", "request": index, "error": error.to_string(),
                "timedOut": matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock)}),
        });
        result
    }

    fn call(
        &mut self,
        server: Server,
        name: &str,
        method: &str,
        route: &str,
        user: Option<&User>,
        body: Option<Value>,
    ) -> io::Result<Reply> {
        let index = self.start_request(server, name, method, route, user, body)?;
        self.finish_request(index)
    }

    fn submit(
        &mut self,
        server: Server,
        user: &User,
        key: &str,
        prompt: &str,
        assertion: &str,
    ) -> io::Result<()> {
        let response = self.call(
            server,
            &format!("submit-{key}"),
            "POST",
            "/v1/jobs",
            Some(user),
            Some(json!({"key": key, "role": "ask", "prompt": prompt})),
        )?;
        self.check(assertion, response.status == 201)
    }

    fn finished(&mut self, server: Server, user: &User, key: &str) -> io::Result<Value> {
        let route = format!("/v1/jobs/{key}?waitSec=5");
        let name = format!("poll-{key}");
        until(
            &format!("job {key} is final"),
            Duration::from_secs(60),
            || {
                let reply = self.call(server, &name, "GET", &route, Some(user), None)?;
                let job = &reply.json["job"];
                let done = matches!(
                    job["status"].as_str(),
                    Some(
                        "succeeded"
                            | "failed"
                            | "limited"
                            | "auth_required"
                            | "unknown"
                            | "timeout"
                    )
                );
                Ok((reply.status == 200 && done).then(|| job.clone()))
            },
        )
    }

    fn cleanup(&mut self) -> io::Result<()> {
        let mut result = Ok(());
        for path in self.releases.iter().rev() {
            result = result.and(fs::write(path, b""));
        }
        for server in self
            .servers
            .iter_mut()
            .rev()
            .filter(|server| !server.finalized)
        {
            result = result.and(server.finish(&mut self.w, ChildWait::Kill).map(|_| ()));
        }
        for index in 0..self.requests.len() {
            if self.requests[index].is_some() {
                result = result.and(self.finish_request(index).map(|_| ()));
            }
        }
        result
    }
}

struct CapturedOutput {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

struct Captured {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    index: usize,
    finalized: bool,
}

#[derive(Clone, Copy)]
enum ChildWait {
    #[cfg(unix)]
    Exit,
    Deadline(Duration),
    Kill,
}

impl Captured {
    fn spawn(w: &mut World, mut command: Command) -> io::Result<Self> {
        let index = w.commands.len();
        let dir = w.root.join("outputs");
        let stdout = dir.join(format!("{index}.out"));
        let stderr = dir.join(format!("{index}.err"));
        let argv: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        let overrides: serde_json::Map<String, Value> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    json!(value.map(|s| s.to_string_lossy())),
                )
            })
            .collect();
        w.commands.push(json!({
            "program": command.get_program().to_string_lossy(), "argv": argv,
            "cwd": command.get_current_dir(), "env": overrides, "code": null, "timedOut": false,
        }));
        let launched = (|| {
            fs::create_dir_all(dir)?;
            command
                .stdout(fs::File::create(&stdout)?)
                .stderr(fs::File::create(&stderr)?)
                .spawn()
        })();
        match launched {
            Ok(child) => Ok(Self {
                child,
                stdout,
                stderr,
                index,
                finalized: false,
            }),
            Err(error) => {
                w.commands[index]["error"] = json!(error.to_string());
                Err(error)
            }
        }
    }

    fn finish(&mut self, w: &mut World, wait: ChildWait) -> io::Result<CapturedOutput> {
        let entry = &mut w.commands[self.index];
        let result: io::Result<CapturedOutput> = (|| {
            let waited = match wait {
                #[cfg(unix)]
                ChildWait::Exit => Some(self.child.wait()?),
                ChildWait::Deadline(timeout) => wait_child(&mut self.child, timeout)?,
                ChildWait::Kill => self.child.try_wait()?,
            };
            let status = match waited {
                Some(status) => status,
                None => {
                    entry["timedOut"] = json!(matches!(wait, ChildWait::Deadline(_)));
                    if let Err(error) = self.child.kill() {
                        // The process may have exited between try_wait and kill.
                        if self.child.try_wait()?.is_none() {
                            return Err(error);
                        }
                    }
                    wait_child(&mut self.child, REAP_TIMEOUT)?.ok_or_else(|| {
                        io::Error::new(io::ErrorKind::TimedOut, "child did not exit after kill")
                    })?
                }
            };
            self.finalized = true;
            entry["code"] = json!(status.code());
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                entry["signal"] = json!(status.signal());
            }
            let stdout = fs::read(&self.stdout)?;
            let stderr = fs::read(&self.stderr)?;
            entry["stdoutBytes"] = json!(stdout);
            entry["stderrBytes"] = json!(stderr);
            let stdout = String::from_utf8_lossy(&stdout).into_owned();
            let stderr = String::from_utf8_lossy(&stderr).into_owned();
            entry["stdout"] = json!(stdout);
            entry["stderr"] = json!(stderr);
            check_startup(status)?;
            if entry["timedOut"] == true {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
            }
            Ok(CapturedOutput {
                status,
                stdout,
                stderr,
            })
        })();
        if let Err(error) = &result {
            entry["error"] = json!(error.to_string());
        }
        result
    }
}

impl Drop for Captured {
    fn drop(&mut self) {
        if !self.finalized {
            let _ = self.child.kill();
            let _ = wait_child(&mut self.child, REAP_TIMEOUT);
        }
    }
}

fn check_startup(status: ExitStatus) -> io::Result<()> {
    if cfg!(windows) && status.code() == Some(-1073741502) {
        return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
    }
    Ok(())
}

fn wait_child(child: &mut Child, timeout: Duration) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        let status = child.try_wait()?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        thread::sleep(INTERVAL);
    }
}

struct PendingRequest {
    name: String,
    thread: JoinHandle<io::Result<Reply>>,
}

struct Reply {
    status: u16,
    content_type: String,
    bytes: Vec<u8>,
    text: String,
    json: Value,
}

fn request(
    address: SocketAddr,
    method: &str,
    route: &str,
    token: Option<&str>,
    payload: Option<&[u8]>,
) -> io::Result<Reply> {
    let mut stream = TcpStream::connect_timeout(&address, REQUEST_TIMEOUT)?;
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
    let mut message =
        format!("{method} {route} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n");
    if let Some(token) = token {
        if token.bytes().any(|b| b.is_ascii_control()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid bearer token",
            ));
        }
        message.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(payload) = payload {
        message.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    } else if method == "POST" {
        message.push_str("Content-Length: 0\r\n");
    }
    message.push_str("\r\n");
    let mut bytes = message.into_bytes();
    bytes.extend_from_slice(payload.unwrap_or_default());
    stream.write_all(&bytes)?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let status = line
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|_| line.starts_with("HTTP/"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "server sent no HTTP status"))?;
    let mut content_type = String::new();
    let mut content_length = None;
    let mut chunked = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete HTTP headers",
            ));
        }
        if line == "\r\n" {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP header"))?;
        if name.eq_ignore_ascii_case("content-type") {
            content_type = value.trim().to_owned();
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(value.trim().parse::<u64>().map_err(io::Error::other)?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.trim().eq_ignore_ascii_case("chunked");
        }
    }
    let mut bytes = Vec::new();
    if chunked {
        read_chunks(&mut reader, &mut bytes)?;
    } else if let Some(length) = content_length {
        read_body_bytes(&mut reader, &mut bytes, length)?;
    } else {
        reader.read_to_end(&mut bytes)?;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Reply {
        status,
        content_type,
        bytes,
        text,
        json,
    })
}

fn read_body_bytes(reader: &mut impl Read, bytes: &mut Vec<u8>, length: u64) -> io::Result<()> {
    let start = bytes.len();
    reader.take(length).read_to_end(bytes)?;
    if u64::try_from(bytes.len() - start).ok() != Some(length) {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete HTTP body",
        ));
    }
    Ok(())
}

fn read_chunks(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let size = line.split(';').next().unwrap_or("").trim();
        let length = u64::from_str_radix(size, 16).map_err(io::Error::other)?;
        if length == 0 {
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "incomplete HTTP trailer",
                    ));
                }
                if line == "\r\n" {
                    return Ok(());
                }
            }
        }
        read_body_bytes(reader, bytes, length)?;
        let mut end = [0; 2];
        reader.read_exact(&mut end)?;
        if end != *b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid HTTP chunk delimiter",
            ));
        }
    }
}
