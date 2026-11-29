use super::{observe, record_flow, Observations};
use crate::harness::{real_path, World};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub fn server_auth(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, "server-auth", |case| {
        let ada = case.user("Ada Lovelace")?;
        case.check(
            &format!("the id is made from the name ({})", ada.id),
            ada.id.starts_with("ada-lovelace"),
        )?;
        let file = case.data.join("server.json");
        let registry = fs::read_to_string(&file)?;
        case.observation("initial registry", json!(registry));
        case.check("server.json holds no token", !registry.contains(&ada.token))?;
        let hashes = registry_hashes(&fs::read_to_string(&file)?, &ada.id)?;
        case.observation("initial stored token hashes", json!(hashes));
        case.check(
            "server.json holds the SHA-256 of the token in tokenHashes",
            hashes == json!([sha256_hex(&ada.token)]),
        )?;

        case.serve(|case, server| {
            let health = case.get(server, "/health", Auth::None)?;
            case.check(
                "/health needs no token",
                health.status == 200 && health.json["ok"] == true,
            )?;
            let none = case.get(server, "/v1/roles", Auth::None)?;
            case.check(
                "no token: 401",
                none.status == 401 && none.json["error"]["code"] == "unauthorized",
            )?;

            for (route, auth, status, name) in [
                (
                    "/v1/roles",
                    Auth::Header("Bearer zs_wrong".into(), "Bearer zs_wrong"),
                    401,
                    "a wrong token: 401",
                ),
                (
                    "/v1/jobs/any",
                    Auth::Header(format!("Bearer {}x", ada.token), "Bearer <initial token>x"),
                    401,
                    "a token with one more letter: 401",
                ),
                (
                    "/v1/roles",
                    Auth::Header(format!("Basic {}", ada.token), "Basic <initial token>"),
                    401,
                    "a token under another scheme: 401",
                ),
                (
                    "/v1/roles",
                    Auth::Header(
                        format!("bearer  {} ", ada.token),
                        "bearer  <initial token> ",
                    ),
                    200,
                    "the bearer scheme in any case and spacing",
                ),
            ] {
                case.status(server, route, auth, status, name)?;
            }
            let roles = case.get(
                server,
                "/v1/roles",
                Auth::Bearer(&ada.token, "initial token"),
            )?;
            let roles = roles
                .json
                .as_array()
                .ok_or_else(|| io::Error::other("expected a role list"))?;
            let names: Vec<_> = roles.iter().map(|role| &role["role"]).collect();
            case.check(
                "only expert text and image roles are offered",
                json!(names) == json!(["ask", "picture", "structured"]),
            )?;
            case.check(
                "the roles show no server path",
                roles.iter().all(|role| role.get("source").is_none()),
            )?;

            let (code, stderr) = case.second_server()?;
            case.check(
                "a second server on the same data folder refuses to start",
                code != Some(0) && stderr.contains("server.lock"),
            )?;

            let renewed = case.admin(&["user", "token", &ada.id])?;
            let token = field(&renewed, "token")?;
            let registry = fs::read_to_string(&file)?;
            case.observation("rotated registry", json!(registry));
            case.check(
                "a new token replaces the stored hash with its own SHA-256",
                registry_hashes(&registry, &ada.id)? == json!([sha256_hex(token)]),
            )?;
            let registry = fs::read_to_string(&file)?;
            case.observation("registry after token rotation", json!(registry));
            case.check("and holds no token", !registry.contains(token))?;
            case.status(
                server,
                "/v1/roles",
                Auth::Bearer(&ada.token, "initial token"),
                401,
                "the old token stops at once",
            )?;
            case.status(
                server,
                "/v1/roles",
                Auth::Bearer(token, "renewed token"),
                200,
                "the new token works without a restart",
            )?;
            let listed = case.admin(&["user", "list"])?;
            case.check(
                "user list shows how many tokens, never one",
                listed[0]["tokens"] == 1 && !listed.to_string().contains("zs_"),
            )?;
            case.admin(&["user", "remove", &ada.id])?;
            case.status(
                server,
                "/v1/roles",
                Auth::Bearer(token, "renewed token"),
                401,
                "a removed user is refused at once",
            )?;
            let is_dir = fs::metadata(case.data.join("users").join(&ada.id))?.is_dir();
            case.observation("removed user's directory remains", json!(is_dir));
            case.check("the folder of a removed user stays", is_dir)?;

            let good = fs::read(&file)?;
            case.observation("registry after user removal", json!(good));
            fs::write(&file, b"{ broken")?;
            case.observation("broken registry bytes", json!(fs::read(&file)?));
            for auth in [Auth::Bearer(token, "renewed token"), Auth::None] {
                let broken = case.get(server, "/v1/roles", auth)?;
                case.check(
                    "a registry that cannot be read lets nobody in",
                    broken.status == 500 && broken.json["error"]["code"] == "unavailable",
                )?;
                let found = leaked_paths(case, &broken);
                case.observation("paths disclosed by broken registry response", json!(found));
                case.check(
                    "the broken registry: the answer names no server path",
                    found.is_empty(),
                )?;
            }

            fs::write(
                &file,
                serde_json::to_vec(
                    &json!({"users":[{"id":"../x","name":"x","createdAt":"t","tokenHashes":[]}]}),
                )?,
            )?;
            case.observation("registry with invalid ID bytes", json!(fs::read(&file)?));
            case.status(
                server,
                "/v1/roles",
                Auth::Bearer(token, "renewed token"),
                500,
                "a registry with an id outside [a-z0-9-] lets nobody in",
            )?;
            fs::write(&file, good)?;
            case.observation("restored registry bytes", json!(fs::read(&file)?));
            Ok(())
        })?;
        // The serve scope kills and reaps the first server before trying the same data directory again.
        case.serve(|case, server| {
            case.status(
                server,
                "/health",
                Auth::None,
                200,
                "after a crash a new server takes the data folder",
            )
        })
    })
}

pub fn server_admin(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, "server-admin", |case| {
        let mut pending = Vec::new();
        let mut failure = None;
        for index in 0..8 {
            let args = case.data_args(&["user", "add", &format!("racer {index}")]);
            match case.world.start_command(&case.exe, &args, &case.cwd) {
                Ok(command) => pending.push((index, command)),
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        let mut codes = [None; 8];
        while !pending.is_empty() {
            if let Some(position) = pending
                .iter()
                .position(|(_, command)| command.is_finished())
            {
                let (index, command) = pending.remove(position);
                match command.finish(case.world) {
                    Ok((code, _, _)) => codes[index] = Some(code),
                    Err(err) => {
                        failure.get_or_insert(err);
                    }
                }
            } else {
                thread::sleep(POLL);
            }
        }
        case.observation("racer exits in launch order", json!(codes));
        if let Some(err) = failure {
            return Err(err);
        }
        case.check("every add succeeded", codes == [Some(0); 8])?;
        let listed = case.admin(&["user", "list"])?;
        let users = listed
            .as_array()
            .ok_or_else(|| io::Error::other("expected a user list"))?;
        case.check("eight users listed", users.len() == 8)?;
        let ids: HashSet<_> = users
            .iter()
            .map(|user| user.get("id").map(Value::to_string))
            .collect();
        case.check("eight distinct ids", ids.len() == 8)?;
        let odd = case.admin(&["user", "add", "  !!"])?;
        let id = field(&odd, "id")?;
        case.check(
            &format!("a name without letters gets a plain id ({id})"),
            id.starts_with("user"),
        )?;
        let long = case.admin(&["user", "add", &"x".repeat(80)])?;
        let id = field(&long, "id")?;
        case.check(
            &format!("a long name gets a short id ({id})"),
            (1..=40).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        )
    })
}

pub fn server_isolation(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_case(bin, out, scratch, "server-isolation", |case| {
        let anna = case.user("Anna")?;
        let boris = case.user("Boris")?;
        let a = || Auth::Bearer(&anna.token, "Anna's token");
        let b = || Auth::Bearer(&boris.token, "Boris's token");
        case.serve(|case, server| {
            let body = json!({"key":"k1","role":"ask","prompt":"hello from A"});
            let first = case.post(server, a(), &body)?;
            case.check(
                "A creates the job",
                first.status == 201 && first.json["created"] == true,
            )?;
            let job = first.json["job"]
                .as_object()
                .ok_or_else(|| io::Error::other("expected A's job object"))?;
            case.check(
                "the job shows no server path and no hash",
                !job.contains_key("dir") && !job.contains_key("requestSha256"),
            )?;
            let done = case.finished(server, a(), "k1")?;
            case.check(
                "A's job ran on A's account, with no error",
                done["status"] == "succeeded"
                    && done["account"] == anna.id
                    && done.get("error") == Some(&Value::Null),
            )?;
            let text = case.get(server, "/v1/jobs/k1/result", a())?;
            case.check(
                "and in A's Codex home",
                text.status == 200 && same_home(&case.cwd, &text.text, &anna.home),
            )?;
            let again = case.post(
                server,
                a(),
                &json!({"prompt":"hello from A","role":"ask","key":"k1","credits":false}),
            )?;
            case.check(
                "the same request (fields in another order) is the same job",
                again.status == 200
                    && again.json["created"] == false
                    && again.json["job"].get("createdAt") == job.get("createdAt"),
            )?;
            let mut changed_effort = body.clone();
            changed_effort["effort"] = json!("high");
            let effort = case.post(server, a(), &changed_effort)?;
            case.check(
                "another effort on the key: 409",
                effort.status == 409
                    && effort.json["error"]["code"] == "key_conflict"
                    && effort.json["error"]["field"] == "key",
            )?;
            let mut changed_prompt = body;
            changed_prompt["prompt"] = json!("something else");
            let other = case.post(server, a(), &changed_prompt)?;
            case.check("another prompt on the key: 409", other.status == 409)?;
            let turns = turn_count(&anna.home, "hello from A")?;
            case.observation("Anna's turns for A's request", json!(turns));
            case.check("A's request ran once", turns == 1)?;

            let creation = job.get("createdAt").map(|value| match value.as_str() {
                Some(text) => text.to_owned(),
                None => value.to_string(),
            });
            for route in [
                "/v1/jobs/k1",
                "/v1/jobs/k1?waitSec=1",
                "/v1/jobs/k1/result",
                "/v1/jobs/k1/result/0",
            ] {
                let peek = case.get(server, route, b())?;
                case.check(
                    &format!("B asks for {route}: 404, never 403"),
                    peek.status == 404 && peek.json["error"]["code"] == "not_found",
                )?;
                case.check(
                    "the answer holds nothing of A's job",
                    !peek.text.contains("hello")
                        && !peek.text.contains(&anna.id)
                        && !peek
                            .text
                            .contains(creation.as_deref().unwrap_or("undefined")),
                )?;
            }
            let theirs = case.post(
                server,
                b(),
                &json!({"key":"k1","role":"ask","prompt":"hello from B"}),
            )?;
            case.check("the key is free for B", theirs.status == 201)?;
            let done = case.finished(server, b(), "k1")?;
            case.check(
                "B's job ran on B's account",
                done["status"] == "succeeded" && done["account"] == boris.id,
            )?;
            let text = case.get(server, "/v1/jobs/k1/result", b())?;
            case.check(
                "and in B's Codex home",
                same_home(&case.cwd, &text.text, &boris.home),
            )?;
            let cross_turns = [
                turn_count(&boris.home, "hello from A")?,
                turn_count(&anna.home, "hello from B")?,
            ];
            case.observation("turns in the other user's home", json!(cross_turns));
            case.check(
                "neither home ran the other's request",
                cross_turns == [0, 0],
            )?;

            let anon = case.post(
                server,
                Auth::None,
                &json!({"key":"k9","role":"ask","prompt":"anyone"}),
            )?;
            case.check("a job without a token is refused", anon.status == 401)?;
            case.status(
                server,
                "/v1/jobs/k1",
                Auth::None,
                401,
                "a look-up without a token is refused",
            )?;
            let users = case.data.join("users");
            let stored = [
                users.join(&anna.id).join("jobs/k9").try_exists()?,
                users.join(&boris.id).join("jobs/k9").try_exists()?,
            ];
            case.observation(
                "anonymous job directories exist for Anna and Boris",
                json!(stored),
            );
            case.check("nothing was stored for it", stored == [false, false])
        })
    })
}

const POLL: Duration = Duration::from_millis(25);
const START_TIMEOUT: Duration = Duration::from_secs(30);
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);

fn run_case(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut Case<'_>) -> io::Result<()>,
) -> io::Result<()> {
    record_flow(bin, out, scratch, id, id, |world, exe, observations| {
        let data = world.dir.join("data");
        let exe = exe.with_file_name(if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        });
        let exe = if cfg!(windows) {
            // Detached workers can keep the executable locked after the server exits.
            let fixture_bin = world.root.join("bin");
            fs::create_dir(&fixture_bin)?;
            let copy = fixture_bin.join("zodchi-server.exe");
            fs::copy(exe, &copy)?;
            copy
        } else {
            exe
        };
        run(&mut Case {
            world,
            observations,
            data,
            cwd: std::env::current_dir()?,
            exe,
        })
    })
}

struct Case<'a> {
    world: &'a mut World,
    observations: &'a mut Observations,
    data: PathBuf,
    cwd: PathBuf,
    exe: PathBuf,
}

struct User {
    id: String,
    token: String,
    home: PathBuf,
}

impl Case<'_> {
    fn check(&mut self, name: &str, passed: bool) -> io::Result<()> {
        // Match Trace.ok's assertion name while retaining the full message on failure.
        let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
        self.world
            .assertion(recorded.into(), passed)
            .map_err(|_| io::Error::other(format!("assertion failed: {name}")))
    }

    fn observation(&mut self, name: &str, value: Value) {
        observe(self.world, self.observations, name, value);
    }

    fn data_args(&self, args: &[&str]) -> Vec<String> {
        args.iter()
            .map(|arg| (*arg).to_owned())
            .chain(["--data".into(), self.data.to_string_lossy().into_owned()])
            .collect()
    }

    fn admin(&mut self, args: &[&str]) -> io::Result<Value> {
        let argv = self.data_args(args);
        let (code, stdout, _) = self.world.command(&self.exe, &argv, &self.cwd)?;
        let value = serde_json::from_str::<Value>(&stdout);
        let truthy = value.as_ref().is_ok_and(|value| match value {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(number) => number.as_f64() != Some(0.0),
            Value::String(text) => !text.is_empty(),
            _ => true,
        });
        self.check(
            &format!("zodchi-server {} {} succeeds", args[0], args[1]),
            code == 0 && truthy,
        )?;
        Ok(value?)
    }

    fn user(&mut self, name: &str) -> io::Result<User> {
        let added = self.admin(&["user", "add", name])?;
        let id = field(&added, "id")?.to_owned();
        let token = field(&added, "token")?.to_owned();
        // Keep the fixture write under data/users even if the CLI returned an invalid path.
        let mut components = Path::new(&id).components();
        if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
            return Err(io::Error::other("user ID is not a single directory name"));
        }
        let home = self.data.join("users").join(&id).join("codex-home");
        fs::write(home.join("fake-auth.json"), b"{}")?;
        self.observation("user fixture signed in", json!({"id": id, "home": home}));
        Ok(User { id, token, home })
    }

    fn serve(&mut self, run: impl FnOnce(&mut Self, &Server) -> io::Result<()>) -> io::Result<()> {
        self.with_server_process(|case, process, command| {
            let deadline = Instant::now() + START_TIMEOUT;
            let address = loop {
                let text = fs::read_to_string(&process.stdout)?;
                if let Some(address) = text
                    .split_once("http://")
                    .and_then(|(_, tail)| tail.split_whitespace().next())
                {
                    let address = address.parse::<SocketAddr>().map_err(|err| {
                        io::Error::other(format!("invalid server address: {err}"))
                    })?;
                    if !address.ip().is_loopback() {
                        return Err(io::Error::other(
                            "server announced an address outside loopback",
                        ));
                    }
                    break address;
                }
                if let Some(status) = process.child.try_wait()? {
                    check_startup(status)?;
                    return Err(io::Error::other(format!(
                        "the server exited with {status} before it listened: {}",
                        fs::read_to_string(&process.stderr)?
                    )));
                }
                if Instant::now() >= deadline {
                    process.timed_out = true;
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the server announced no address in 30 s",
                    ));
                }
                thread::sleep(POLL);
            };
            case.observation(
                "server listening",
                json!({"command": command, "address": address}),
            );
            run(case, &Server { address, command })
        })
    }

    fn second_server(&mut self) -> io::Result<(Option<i32>, String)> {
        self.with_server_process(|_, process, _| {
            let status = wait_exit(&mut process.child, START_TIMEOUT, "second server");
            process.timed_out = status
                .as_ref()
                .is_err_and(|err| err.kind() == io::ErrorKind::TimedOut);
            let status = status?;
            check_startup(status)?;
            Ok((status.code(), fs::read_to_string(&process.stderr)?))
        })
    }

    // World handles the regular admin calls. The serve calls need the same environment with
    // a separate readiness deadline and a live child accessible to the HTTP scenario.
    fn with_server_process<T>(
        &mut self,
        run: impl FnOnce(&mut Self, &mut ServerProcess, usize) -> io::Result<T>,
    ) -> io::Result<T> {
        let args = self.data_args(&["serve", "--listen", "127.0.0.1:0"]);
        let index = self.world.commands.len();
        self.world.commands.push(json!({
            "program": self.exe, "argv": args, "cwd": self.cwd,
            "code": null, "stdout": null, "stderr": null, "timedOut": false,
        }));

        let result: io::Result<T> = (|| {
            let mut process = ServerProcess::spawn(self, &args, index)?;
            let result = run(self, &mut process, index);
            let cleanup = process.stop();
            let entry = &mut self.world.commands[index];
            if let Ok((status, killed)) = &cleanup {
                entry["code"] = json!(status.code());
                entry["killRequested"] = json!(killed);
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    entry["signal"] = json!(status.signal());
                }
            }
            entry["timedOut"] = json!(process.timed_out);
            if let Err(err) = &cleanup {
                entry["cleanupError"] = json!(err.to_string());
            }
            let captured = (|| -> io::Result<()> {
                let stdout = fs::read(&process.stdout)?;
                let stderr = fs::read(&process.stderr)?;
                entry["stdout"] = json!(String::from_utf8_lossy(&stdout));
                entry["stderr"] = json!(String::from_utf8_lossy(&stderr));
                entry["stdoutBytes"] = json!(stdout);
                entry["stderrBytes"] = json!(stderr);
                Ok(())
            })();
            let value = result?;
            let (status, _) = cleanup?;
            check_startup(status)?;
            captured?;
            Ok(value)
        })();
        if let Err(err) = &result {
            self.world.commands[index]["error"] = json!(err.to_string());
        }
        result
    }

    fn get(&mut self, server: &Server, route: &str, auth: Auth<'_>) -> io::Result<Response> {
        self.call(server, "GET", route, auth, None)
    }

    fn post(&mut self, server: &Server, auth: Auth<'_>, body: &Value) -> io::Result<Response> {
        self.call(server, "POST", "/v1/jobs", auth, Some(body))
    }

    fn call(
        &mut self,
        server: &Server,
        method: &str,
        route: &str,
        auth: Auth<'_>,
        body: Option<&Value>,
    ) -> io::Result<Response> {
        let (header, binding) = auth.header();
        let payload = body.map(Value::to_string);
        let result = exchange(
            server.address,
            method,
            route,
            header.as_deref(),
            payload.as_deref(),
        );
        let request = json!({
            "serverCommand": server.command, "method": method, "route": route,
            "authorization": binding, "body": payload,
        });
        match &result {
            Ok(response) => self.observation(
                "HTTP exchange",
                json!({
                    "request": request,
                    "status": response.status, "contentType": response.content_type,
                    "body": response.text, "bodyBytes": response.bytes,
                }),
            ),
            Err(err) => self.observation(
                "HTTP exchange",
                json!({
                    "request": request, "error": err.to_string(),
                }),
            ),
        }
        result
    }

    fn status(
        &mut self,
        server: &Server,
        route: &str,
        auth: Auth<'_>,
        expected: u16,
        name: &str,
    ) -> io::Result<()> {
        let response = self.get(server, route, auth)?;
        self.check(name, response.status == expected)
    }

    fn finished(&mut self, server: &Server, auth: Auth<'_>, key: &str) -> io::Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let route = format!("/v1/jobs/{key}?waitSec=5");
        loop {
            let response = self.get(server, &route, auth.clone())?;
            let job = &response.json["job"];
            if response.status == 200
                && matches!(
                    job["status"].as_str(),
                    Some(
                        "succeeded"
                            | "failed"
                            | "limited"
                            | "auth_required"
                            | "unknown"
                            | "timeout"
                    )
                )
            {
                return Ok(job.clone());
            }
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("timed out waiting for job {key} to be final"),
                ));
            }
            thread::sleep(POLL);
        }
    }
}

struct Server {
    address: SocketAddr,
    command: usize,
}

struct ServerProcess {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    reaped: bool,
    timed_out: bool,
}

impl ServerProcess {
    fn spawn(case: &Case<'_>, args: &[String], index: usize) -> io::Result<Self> {
        let w = &case.world;
        let stdout = w.dir.join(format!("server-{index}.stdout"));
        let stderr = w.dir.join(format!("server-{index}.log"));
        let mut command = Command::new(&case.exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let child = command
            .args(args)
            .current_dir(&case.cwd)
            .env("HOME", &w.home)
            .env("USERPROFILE", &w.home)
            .env("ZODCHI_HOME", &w.zhome)
            .env("CODEX_HOME", &w.codex)
            .env("ZODCHI_ROLES", &w.roles)
            .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
            .env(
                "ZODCHI_CODEX_BIN",
                w.checkout()?.join("scripts/e2e/fake-codex.mjs"),
            )
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST")
            .stdin(Stdio::null())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()?;
        Ok(Self {
            child,
            stdout,
            stderr,
            reaped: false,
            timed_out: false,
        })
    }

    fn stop(&mut self) -> io::Result<(ExitStatus, bool)> {
        let (status, killed) = if let Some(status) = self.child.try_wait()? {
            (status, false)
        } else {
            match self.child.kill() {
                Ok(()) => (
                    wait_exit(&mut self.child, Duration::from_secs(10), "killed server")?,
                    true,
                ),
                Err(err) => (self.child.try_wait()?.ok_or(err)?, false),
            }
        };
        self.reaped = true;
        Ok((status, killed))
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.stop();
        }
    }
}

fn wait_exit(child: &mut Child, timeout: Duration, name: &str) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{name} did not exit in {} s", timeout.as_secs()),
            ));
        }
        thread::sleep(POLL);
    }
}

fn check_startup(status: ExitStatus) -> io::Result<()> {
    if cfg!(windows) && status.code() == Some(-1073741502) {
        return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
    }
    Ok(())
}

#[derive(Clone)]
enum Auth<'a> {
    None,
    Bearer(&'a str, &'static str),
    Header(String, &'static str),
}

impl Auth<'_> {
    fn header(self) -> (Option<String>, Option<String>) {
        match self {
            Self::None => (None, None),
            Self::Bearer(token, name) => (
                Some(format!("Bearer {token}")),
                Some(format!("Bearer <{name}>")),
            ),
            Self::Header(value, binding) => (Some(value), Some(binding.into())),
        }
    }
}

struct Response {
    status: u16,
    content_type: String,
    bytes: Vec<u8>,
    text: String,
    json: Value,
}

fn exchange(
    address: SocketAddr,
    method: &str,
    route: &str,
    authorization: Option<&str>,
    payload: Option<&str>,
) -> io::Result<Response> {
    let mut socket = TcpStream::connect_timeout(&address, HTTP_TIMEOUT)?;
    socket.set_read_timeout(Some(HTTP_TIMEOUT))?;
    socket.set_write_timeout(Some(HTTP_TIMEOUT))?;
    let mut head = format!("{method} {route} HTTP/1.1\r\nConnection: close\r\n");
    if let Some(value) = authorization {
        if value
            .bytes()
            .any(|byte| byte < b' ' && byte != b'\t' || byte == 0x7f)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Authorization header",
            ));
        }
        head.push_str(&format!("Authorization: {value}\r\n"));
    }
    if let Some(body) = payload {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    head.push_str(&format!("Host: {address}\r\n\r\n"));
    socket.write_all(head.as_bytes())?;
    if let Some(body) = payload {
        socket.write_all(body.as_bytes())?;
    }

    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut status_line = line.split_whitespace();
    if !matches!(status_line.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid HTTP response status line",
        ));
    }
    let status = status_line
        .next()
        .filter(|code| code.len() == 3)
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response status")
        })?;
    let mut content_type = String::new();
    let mut content_length = None;
    let mut chunked = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete HTTP response head",
            ));
        }
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP response header")
        })?;
        if name.eq_ignore_ascii_case("Content-Type") {
            content_type = value.trim().to_owned();
        } else if name.eq_ignore_ascii_case("Content-Length") {
            content_length = Some(value.trim().parse::<u64>().map_err(io::Error::other)?);
        } else if name.eq_ignore_ascii_case("Transfer-Encoding") {
            chunked = value
                .split(',')
                .any(|item| item.trim().eq_ignore_ascii_case("chunked"));
        }
    }
    let mut bytes = Vec::new();
    if chunked {
        read_chunks(&mut reader, &mut bytes)?;
    } else if let Some(length) = content_length {
        read_body(&mut reader, length, &mut bytes)?;
    } else {
        reader.read_to_end(&mut bytes)?;
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let json = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(Response {
        status,
        content_type,
        bytes,
        text,
        json,
    })
}

fn read_body(reader: &mut impl Read, length: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
    if io::copy(&mut reader.take(length), bytes)? != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete HTTP response body",
        ));
    }
    Ok(())
}

fn read_chunks(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        let size = line.split_once(';').map_or(line.as_str(), |(size, _)| size);
        let length = u64::from_str_radix(size.trim(), 16).map_err(io::Error::other)?;
        if length == 0 {
            break;
        }
        read_body(reader, length, bytes)?;
        let mut crlf = [0; 2];
        reader.read_exact(&mut crlf)?;
        if &crlf != b"\r\n" {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid HTTP chunk terminator",
            ));
        }
    }
    // Consume the optional trailers and final empty line.
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete HTTP chunk trailers",
            ));
        }
        if line == "\r\n" {
            return Ok(());
        }
    }
}

fn field<'a>(json: &'a Value, key: &str) -> io::Result<&'a str> {
    json[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("expected string field {key}")))
}

fn registry_hashes(text: &str, id: &str) -> io::Result<Value> {
    let value: Value = serde_json::from_str(text)?;
    let hashes = value["users"]
        .as_array()
        .and_then(|users| users.iter().find(|user| user["id"] == id))
        .and_then(|user| user.get("tokenHashes"));
    Ok(hashes.cloned().unwrap_or(Value::Null))
}

fn leaked_paths(case: &Case<'_>, answer: &Response) -> Vec<String> {
    fn collect(value: &Value, text: &mut String) {
        match value {
            Value::String(value) => {
                text.push('\n');
                text.push_str(&value.to_lowercase());
            }
            Value::Array(values) => values.iter().for_each(|value| collect(value, text)),
            Value::Object(values) => values.values().for_each(|value| collect(value, text)),
            _ => {}
        }
    }

    let mut text = answer.text.to_lowercase();
    collect(&answer.json, &mut text);
    let mut needles = ["server.json", "users\\", "users/", "codex-home"]
        .map(str::to_owned)
        .to_vec();
    for path in [&case.data, &case.world.dir, &case.world.root] {
        let path = path.to_string_lossy().to_lowercase();
        needles.extend([path.replace('\\', "/"), path.replace('/', "\\")]);
    }
    needles
        .into_iter()
        .filter(|path| text.contains(path))
        .collect()
}

fn same_home(cwd: &Path, text: &str, expected: &Path) -> bool {
    let actual = text.strip_prefix("CODEX_HOME=").unwrap_or(text);
    let actual = cwd.join(actual);
    let actual = real_path(&actual).unwrap_or(actual);
    let expected = real_path(expected).unwrap_or_else(|_| expected.to_owned());
    if cfg!(windows) {
        let a = actual.to_string_lossy().replace('/', "\\").to_lowercase();
        let b = expected.to_string_lossy().replace('/', "\\").to_lowercase();
        a.trim_end_matches('\\') == b.trim_end_matches('\\')
    } else {
        actual == expected
    }
}

fn turn_count(home: &Path, needle: &str) -> io::Result<usize> {
    let text = match fs::read_to_string(home.join("fake-turns.jsonl")) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut count = 0;
    for line in text.split('\n').filter(|line| !line.is_empty()) {
        let turn = serde_json::from_str::<Value>(line)?;
        count += usize::from(field(&turn, "prompt")?.contains(needle));
    }
    Ok(count)
}

// Compute the expected digest from the issued token independently of the server's
// registry code. The e2e crate has no direct SHA-256 dependency.
fn sha256_hex(token: &str) -> String {
    use std::fmt::Write as _;

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = token.as_bytes().to_vec();
    padded.push(0x80);
    let zeroes = (64 + 56 - padded.len() % 64) % 64;
    padded.resize(padded.len() + zeroes, 0);
    padded.extend_from_slice(&(token.len() as u64 * 8).to_be_bytes());

    for block in padded.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(bytes.try_into().expect("a four-byte word"));
        }
        for i in 16..64 {
            let x = words[i - 15];
            let y = words[i - 2];
            let s0 = x.rotate_right(7) ^ x.rotate_right(18) ^ (x >> 3);
            let s1 = y.rotate_right(17) ^ y.rotate_right(19) ^ (y >> 10);
            words[i] = words[i - 16]
                .wrapping_add(s0)
                .wrapping_add(words[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for (constant, word) in K.into_iter().zip(words) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(constant)
                .wrapping_add(word);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            [a, b, c, d, e, f, g, h] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (hash, word) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *hash = hash.wrapping_add(word);
        }
    }

    let mut hex = String::with_capacity(64);
    for word in state {
        write!(&mut hex, "{word:08x}").expect("writing to a String");
    }
    hex
}
