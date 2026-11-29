use super::{observe, record_flow, Observations};
use crate::harness::{real_path, selected_codex_fixture, World};
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const POLL: Duration = Duration::from_millis(25);
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
const FINAL_TIMEOUT: Duration = Duration::from_secs(60);
const BODY_LIMIT: usize = 32 * 1024 * 1024;
const CHUNK_SIZE: usize = 1024 * 1024;

pub fn server_results(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run(bin, out, scratch, "server-results", results)
}

pub fn server_admission(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run(bin, out, scratch, "server-admission", admission)
}

pub fn server_diagnostics(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run(bin, out, scratch, "server-diagnostics", diagnostics)
}

fn run(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    scenario: fn(&mut Fixture<'_>) -> io::Result<()>,
) -> io::Result<()> {
    record_flow(bin, out, scratch, id, id, |w, _, observations| {
        let name = if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        };
        let mut exe = bin.join(name);
        if cfg!(windows) {
            // Detached workers must stay off the candidate build artifacts.
            let copy = w.root.join("bin").join(name);
            fs::create_dir_all(w.root.join("bin"))?;
            fs::copy(&exe, &copy)?;
            exe = copy;
        }
        let cwd = env::current_dir()?;
        let data = w.dir.join("data");
        let fake = selected_codex_fixture(false)?;
        let mut fixture = Fixture {
            w,
            observations,
            exe,
            cwd,
            data,
            fake,
        };
        let result = scenario(&mut fixture);
        if let Err(error) = &result {
            fixture.observe("failure", json!(error.to_string()));
        }
        result
    })
}

struct User {
    name: String,
    token: String,
    home: PathBuf,
}

struct Fixture<'a> {
    w: &'a mut World,
    observations: &'a mut Observations,
    exe: PathBuf,
    cwd: PathBuf,
    data: PathBuf,
    fake: PathBuf,
}

impl Fixture<'_> {
    fn observe(&mut self, name: &str, value: Value) {
        observe(self.w, self.observations, name, value);
    }

    fn check(&mut self, name: impl AsRef<str>, passed: bool) -> io::Result<()> {
        let name = name.as_ref();
        // Trace.ok keeps the assertion name before the diagnostic suffix.
        let short = name.split_once(": ").map_or(name, |(short, _)| short);
        self.w.assertion(short.to_owned(), passed)
    }

    fn user(&mut self, name: &str, signed_in: bool) -> io::Result<User> {
        let args = [
            "user".into(),
            "add".into(),
            name.into(),
            "--data".into(),
            self.data.to_string_lossy().into_owned(),
        ];
        let (code, out, _) = self.w.command(&self.exe, &args, &self.cwd)?;
        let added: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        self.check(
            "zodchi-server user add succeeds",
            code == 0 && added.is_object(),
        )?;
        let id = added["id"]
            .as_str()
            .filter(|id| {
                !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
            .ok_or_else(|| io::Error::other("user add did not return a user ID"))?;
        let token = added["token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| io::Error::other("user add did not return a token"))?;
        let home = self.data.join("users").join(id).join("codex-home");
        let auth = home.join("fake-auth.json");
        if signed_in {
            fs::write(&auth, "{}")?;
        }
        self.observe(
            "user",
            json!({
                "name": name, "id": id, "home": home, "fakeAuth": snapshot(&auth)?,
            }),
        );
        Ok(User {
            name: name.to_owned(),
            token: token.to_owned(),
            home,
        })
    }

    fn with_server(
        &mut self,
        extra: &[&str],
        run: impl FnOnce(&mut Self, &Server) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut args = vec![
            "serve".to_owned(),
            "--listen".into(),
            "127.0.0.1:0".into(),
            "--data".into(),
            self.data.to_string_lossy().into_owned(),
        ];
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        let slot = self.w.commands.len();
        let stdout = self.w.dir.join(format!("server-{slot}.stdout"));
        let stderr = self.w.dir.join(format!("server-{slot}.stderr"));
        self.w.commands.push(json!({
            "program": self.exe, "argv": args, "cwd": self.cwd,
            "code": null, "signal": null, "stdout": null, "stderr": null, "timedOut": false,
        }));
        // World uses this same environment for its foreground admin commands.
        // The shared fake implements the image, auth and held-turn protocols of the oracle.
        let spawned = (|| -> io::Result<Child> {
            let mut command = Command::new(&self.exe);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            command
                .args(&args)
                .current_dir(&self.cwd)
                .env("HOME", &self.w.home)
                .env("USERPROFILE", &self.w.home)
                .env("ZODCHI_HOME", &self.w.zhome)
                .env("CODEX_HOME", &self.w.codex)
                .env("ZODCHI_CHECK_SLOT_DIR", self.w.dir.join("check-slot"))
                .env("ZODCHI_ROLES", &self.w.roles)
                .env("ZODCHI_CODEX_BIN", &self.fake)
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .stdin(Stdio::null())
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?)
                .spawn()
        })();
        let mut server = match spawned {
            Ok(child) => Server {
                child,
                stdout,
                stderr,
                address: None,
            },
            Err(error) => {
                self.w.commands[slot]["error"] = json!(error.to_string());
                return Err(error);
            }
        };
        let ready = server.wait_ready();
        let timed_out = ready
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::TimedOut);
        let result = ready.and_then(|address| {
            server.address = Some(address);
            self.observe("server-ready", json!({ "address": address.to_string() }));
            run(self, &server)
        });
        let reaped = server.stop();
        let entry = &mut self.w.commands[slot];
        entry["timedOut"] = json!(timed_out);
        if let Ok(status) = &reaped {
            entry["code"] = json!(status.code());
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                entry["signal"] = json!(status.signal());
            }
        }
        if let Err(error) = &result {
            entry["error"] = json!(error.to_string());
        }
        let captured = (|| -> io::Result<()> {
            for (field, path) in [("stdout", &server.stdout), ("stderr", &server.stderr)] {
                let bytes = fs::read(path)?;
                entry[field] = json!(String::from_utf8_lossy(&bytes));
                entry[format!("{field}Bytes")] = json!(bytes);
            }
            Ok(())
        })();
        self.observe(
            "server-exit",
            json!({
                "command": slot, "reaped": reaped.is_ok(),
                "stopError": reaped.as_ref().err().map(ToString::to_string),
            }),
        );
        result.and(reaped.map(|_| ())).and(captured)
    }

    fn request(
        &mut self,
        server: &Server,
        user: &User,
        method: &str,
        route: &str,
        body: Body<'_>,
        timeout: Duration,
    ) -> io::Result<Answer> {
        let response = server.request(user, method, route, body, timeout);
        self.observe(
            "http",
            json!({
                "method": method, "route": route, "user": user.name,
                "address": server.address.map(|addr| addr.to_string()),
                "connection": "close",
                "authorization": format!("Bearer {}", user.token),
                "request": body.record(method),
                "response": response.as_ref().ok().map(Answer::record),
                "error": response.as_ref().err().map(ToString::to_string),
                "timedOut": response.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::TimedOut),
            }),
        );
        response
    }

    fn get(&mut self, server: &Server, user: &User, route: &str) -> io::Result<Answer> {
        self.request(server, user, "GET", route, Body::Empty, HTTP_TIMEOUT)
    }

    fn post(&mut self, server: &Server, user: &User, body: &str) -> io::Result<Answer> {
        self.request(
            server,
            user,
            "POST",
            "/v1/jobs",
            Body::Json(body),
            HTTP_TIMEOUT,
        )
    }

    fn finished(&mut self, server: &Server, user: &User, key: &str) -> io::Result<Value> {
        let deadline = Instant::now() + FINAL_TIMEOUT;
        let route = format!("/v1/jobs/{key}?waitSec=5");
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("job {key} is not final"),
                ));
            }
            let answer = self.request(server, user, "GET", &route, Body::Empty, left)?;
            let job = &answer.json["job"];
            if answer.status == 200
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
                self.observe("job-final", json!({ "key": key, "job": job }));
                return Ok(job.clone());
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn file(&mut self, name: &str, path: &Path) -> io::Result<Option<Vec<u8>>> {
        let bytes = snapshot(path)?;
        // The trace publisher omits inputBytes from its public copy of the receipt.
        self.observe(name, json!({ "path": path, "inputBytes": bytes }));
        Ok(bytes)
    }

    fn required_file(&mut self, name: &str, path: &Path) -> io::Result<Vec<u8>> {
        self.file(name, path)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing {}", path.display()),
            )
        })
    }

    fn stderr(&mut self, server: &Server, name: &str) -> io::Result<String> {
        let log = String::from_utf8_lossy(&fs::read(&server.stderr)?).into_owned();
        self.observe(name, json!(log));
        Ok(log)
    }

    fn no_paths(&mut self, answer: &Answer, what: &str) -> io::Result<()> {
        fn strings(value: &Value, all: &mut String) {
            match value {
                Value::String(text) => {
                    all.push('\n');
                    all.push_str(&text.to_lowercase());
                }
                Value::Array(values) => values.iter().for_each(|value| strings(value, all)),
                Value::Object(map) => map.values().for_each(|value| strings(value, all)),
                _ => {}
            }
        }
        let mut all = answer.text().to_lowercase();
        strings(&answer.json, &mut all);
        let mut needles = vec![
            "server.json".into(),
            "users\\".into(),
            "users/".into(),
            "codex-home".into(),
        ];
        for path in [&self.data, &self.w.dir, &self.w.root] {
            let path = path.to_string_lossy().to_lowercase();
            needles.push(path.replace('\\', "/"));
            needles.push(path.replace('/', "\\"));
        }
        self.check(
            format!("{what}: the answer names no server path"),
            !needles.iter().any(|n| all.contains(n.as_str())),
        )
    }

    fn clean(&mut self, answer: &Answer, what: &str) -> io::Result<()> {
        let needles = [
            "private",
            "auth.json",
            "denied",
            "Cannot write",
            "cannot read /",
            "permission",
        ];
        let text = answer.text();
        self.check(
            format!("{what}: no raw diagnostic"),
            !needles.iter().any(|n| text.contains(*n)),
        )?;
        self.no_paths(answer, what)
    }
}

fn snapshot(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

struct Server {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    address: Option<SocketAddr>,
}

impl Server {
    fn wait_ready(&mut self) -> io::Result<SocketAddr> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait()? {
                if status.code() == Some(-1073741502) {
                    return Err(io::Error::other(
                        "zodchi-server STATUS_DLL_INIT_FAILED (0xC0000142)",
                    ));
                }
                return Err(io::Error::other(format!(
                    "zodchi-server exited before listening: {status}"
                )));
            }
            let output = fs::read_to_string(&self.stdout)?;
            if let Some((_, announced)) = output.split_once("listening on http://") {
                if let Some((address, _)) = announced.split_once(' ') {
                    let addr: SocketAddr = address.parse().map_err(io::Error::other)?;
                    if !addr.ip().is_loopback() || addr.port() == 0 {
                        return Err(io::Error::other(
                            "zodchi-server did not bind a loopback port",
                        ));
                    }
                    return Ok(addr);
                }
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the server announced no address in 30 s",
                ));
            }
            thread::sleep(POLL);
        }
    }

    fn stop(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.child.try_wait()? {
            return Ok(status);
        }
        if let Err(error) = self.child.kill() {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            return Err(error);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the killed server did not exit within 10 s",
                ));
            }
            thread::sleep(POLL);
        }
    }

    fn request(
        &self,
        user: &User,
        method: &str,
        route: &str,
        body: Body<'_>,
        timeout: Duration,
    ) -> io::Result<Answer> {
        let deadline = Instant::now() + timeout;
        let addr = self
            .address
            .ok_or_else(|| io::Error::other("server is not ready"))?;
        let mut stream = TcpStream::connect_timeout(&addr, time_left(deadline)?)?;
        stream.set_write_timeout(Some(time_left(deadline)?))?;
        write!(
            stream, "{method} {route} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {}\r\n",
            user.token,
        )?;
        match body {
            Body::Empty if method == "PUT" => stream.write_all(b"Content-Length: 0\r\n\r\n")?,
            Body::Empty => stream.write_all(b"\r\n")?,
            Body::Json(text) => {
                write!(
                    stream,
                    "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                    text.len()
                )?;
                stream.write_all(text.as_bytes())?;
            }
            Body::Announced(length) => {
                write!(
                    stream,
                    "Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
                )?;
                // Leave the write half open and send no body. The server must answer from the head.
            }
            Body::Chunked { prefix, length } => {
                stream.write_all(
                    b"Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
                )?;
                // Read concurrently, since the server can reply while the last chunk is still in flight.
                let mut writer = stream.try_clone()?;
                return thread::scope(|scope| {
                    let sending = scope.spawn(move || {
                        let result = write_chunks(&mut writer, deadline, prefix, length);
                        if result.is_err() {
                            let _ = writer.shutdown(Shutdown::Write);
                        }
                        result
                    });
                    let response = read_answer(&stream, deadline);
                    let _ = stream.shutdown(Shutdown::Both);
                    let write_result = sending
                        .join()
                        .map_err(|_| io::Error::other("HTTP body writer panicked"))?;
                    // A write cut off by a complete response is legitimate. An incomplete reply fails.
                    match (response, write_result) {
                        (Ok(answer), _) => Ok(answer),
                        (Err(error), _) if error.kind() == io::ErrorKind::TimedOut => Err(error),
                        (Err(read_error), write) => Err(write.err().unwrap_or(read_error)),
                    }
                });
            }
        }
        read_answer(&stream, deadline)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
        }
    }
}

#[derive(Clone, Copy)]
enum Body<'a> {
    Empty,
    Json(&'a str),
    Announced(usize),
    Chunked { prefix: &'a str, length: usize },
}

impl Body<'_> {
    fn record(self, method: &str) -> Value {
        match self {
            Self::Empty if method == "PUT" => json!({ "contentLength": 0, "body": null }),
            Self::Empty => json!({ "body": null }),
            Self::Json(text) => {
                json!({ "contentType": "application/json", "contentLength": text.len(), "body": text })
            }
            Self::Announced(length) => {
                json!({ "contentType": "application/json", "contentLength": length, "body": null })
            }
            Self::Chunked { prefix, length } => json!({
                "contentType": "application/json", "transferEncoding": "chunked",
                "body": { "prefix": prefix, "paddingByte": b' ', "length": length, "chunkSize": CHUNK_SIZE },
            }),
        }
    }
}

struct Answer {
    status: u16,
    kind: String,
    body: Vec<u8>,
    json: Value,
}

impl Answer {
    fn from_body(status: u16, kind: String, body: Vec<u8>) -> Self {
        let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Self {
            status,
            kind,
            body,
            json,
        }
    }

    fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    fn record(&self) -> Value {
        let body = if self.kind.starts_with("image/") {
            json!(self.body)
        } else {
            match std::str::from_utf8(&self.body) {
                Ok(text) => json!(text),
                Err(_) => json!(self.body),
            }
        };
        json!({ "status": self.status, "contentType": self.kind, "body": body, "json": self.json })
    }
}

fn time_left(deadline: Instant) -> io::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "HTTP deadline elapsed",
        ));
    }
    Ok(left)
}

fn socket_error(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, error)
    } else {
        error
    }
}

// Refresh the socket timeout for each actual read, so a trickle of bytes
// cannot extend the total request deadline.
struct DeadlineReader<'a>(&'a TcpStream, Instant);

impl Read for DeadlineReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(time_left(self.1)?))?;
        let mut stream = self.0;
        stream.read(bytes).map_err(socket_error)
    }
}

fn read_answer(stream: &TcpStream, deadline: Instant) -> io::Result<Answer> {
    fn line(reader: &mut impl BufRead) -> io::Result<String> {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        if !line.ends_with("\r\n") {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete HTTP response",
            ));
        }
        line.truncate(line.len() - 2);
        Ok(line)
    }

    let mut reader = BufReader::new(DeadlineReader(stream, deadline));
    let status_line = line(&mut reader)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| io::Error::other("missing HTTP status"))?
        .parse::<u16>()
        .map_err(io::Error::other)?;
    let mut kind = String::new();
    let mut length = None;
    let mut chunked = false;
    loop {
        let header = line(&mut reader)?;
        if header.is_empty() {
            break;
        }
        let (key, value) = header
            .split_once(':')
            .ok_or_else(|| io::Error::other("invalid HTTP header"))?;
        match key.to_ascii_lowercase().as_str() {
            "content-type" => kind = value.trim().to_owned(),
            "content-length" => {
                length = Some(value.trim().parse::<u64>().map_err(io::Error::other)?)
            }
            "transfer-encoding" => chunked = value.trim().eq_ignore_ascii_case("chunked"),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let size = line(&mut reader)?;
            let size = size.split(';').next().unwrap_or_default();
            let size = u64::from_str_radix(size, 16).map_err(io::Error::other)?;
            if size == 0 {
                while !line(&mut reader)?.is_empty() {}
                break;
            }
            read_bytes(&mut reader, &mut body, size)?;
            if !line(&mut reader)?.is_empty() {
                return Err(io::Error::other("invalid HTTP chunk terminator"));
            }
        }
    } else if let Some(length) = length {
        read_bytes(&mut reader, &mut body, length)?;
    } else {
        reader.read_to_end(&mut body)?;
    }
    Ok(Answer::from_body(status, kind, body))
}

fn read_bytes(reader: &mut impl Read, body: &mut Vec<u8>, length: u64) -> io::Result<()> {
    if reader.take(length).read_to_end(body)? != length as usize {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete HTTP body",
        ));
    }
    Ok(())
}

fn write_chunks(
    stream: &mut TcpStream,
    deadline: Instant,
    prefix: &str,
    length: usize,
) -> io::Result<()> {
    let mut bytes = vec![b' '; CHUNK_SIZE];
    bytes[..prefix.len()].copy_from_slice(prefix.as_bytes());
    let result = (|| -> io::Result<()> {
        for offset in (0..length).step_by(CHUNK_SIZE) {
            let size = CHUNK_SIZE.min(length - offset);
            stream.set_write_timeout(Some(time_left(deadline)?))?;
            write!(stream, "{size:x}\r\n")?;
            stream.write_all(&bytes[..size])?;
            stream.write_all(b"\r\n")?;
            if offset == 0 {
                bytes[..prefix.len()].fill(b' ');
            }
        }
        stream.write_all(b"0\r\n\r\n")
    })();
    result.map_err(socket_error)
}

fn job_body(key: &str, role: &str, prompt: &str) -> String {
    format!(
        r#"{{"key":{},"role":{},"prompt":{}}}"#,
        json!(key),
        json!(role),
        json!(prompt)
    )
}

fn same_path(observed: &Value, expected: &Path) -> bool {
    fn resolved(path: &Path) -> Option<PathBuf> {
        real_path(path).or_else(|_| std::path::absolute(path)).ok()
    }
    let Some(actual) = observed.as_str().and_then(|s| resolved(Path::new(s))) else {
        return false;
    };
    let Some(expected) = resolved(expected) else {
        return false;
    };
    if cfg!(windows) {
        actual.to_string_lossy().to_lowercase() == expected.to_string_lossy().to_lowercase()
    } else {
        actual == expected
    }
}

fn expect_status(
    f: &mut Fixture<'_>,
    response: Answer,
    expected: u16,
    name: impl AsRef<str>,
) -> io::Result<()> {
    f.check(name, response.status == expected)
}

fn results(f: &mut Fixture<'_>) -> io::Result<()> {
    let anna = f.user("Anna", true)?;
    let unsigned = f.user("Nobody", false)?;
    f.with_server(&[], |f, server| {
        for (key, role, prompt) in [
            ("text-1", "ask", "plain"),
            ("json-1", "structured", "schema"),
            ("png-1", "picture", "a dot"),
            ("fail-1", "ask", "FAIL now"),
        ] {
            let created = f.post(server, &anna, &job_body(key, role, prompt))?;
            expect_status(f, created, 201, format!("{key} created"))?;
        }

        let text_job = f.finished(server, &anna, "text-1")?;
        f.check("text-1 succeeded", text_job["status"] == "succeeded")?;
        let text = f.get(server, &anna, "/v1/jobs/text-1/result")?;
        f.check(
            "a text result is text/plain",
            text.status == 200 && text.kind.starts_with("text/plain"),
        )?;

        let json_job = f.finished(server, &anna, "json-1")?;
        f.check("json-1 succeeded", json_job["status"] == "succeeded")?;
        let data = f.get(server, &anna, "/v1/jobs/json-1/result")?;
        f.check(
            "a schema result is its JSON",
            data.status == 200
                && data.kind == "application/json"
                && same_path(&data.json["codexHome"], &anna.home),
        )?;

        let image_job = f.finished(server, &anna, "png-1")?;
        f.check("png-1 succeeded", image_job["status"] == "succeeded")?;
        image_results(f, server, &anna)?;

        let ended = f.finished(server, &anna, "fail-1")?;
        f.check("fail-1 failed", ended["status"] == "failed")?;
        let failed = f.get(server, &anna, "/v1/jobs/fail-1/result")?;
        f.check(
            "a failed job's result: 422 job_failed",
            failed.status == 422
                && failed.json["status"] == "failed"
                && failed.json["error"]["code"] == "job_failed",
        )?;
        f.check(
            "the stored error text does not reach the client",
            !failed.text().contains("boom"),
        )?;
        let failed_path = anna
            .home
            .with_file_name("jobs")
            .join("fail-1")
            .join("job.json");
        let stored_failure = f.required_file("stored-failure", &failed_path)?;
        f.check(
            "the job folder keeps it",
            String::from_utf8_lossy(&stored_failure).contains("boom"),
        )?;

        result_refusals(f, server, &anna)?;
        result_limits(f, server, &anna)?;

        let same = job_body("same-1", "ask", "hello");
        let created = f.post(server, &anna, &same)?;
        expect_status(f, created, 201, "created")?;
        let role = f.w.roles.join("ask.json");
        fs::write(
            &role,
            r#"{"mode":"expert","model":"other-model","effort":"high"}"#,
        )?;
        f.file("changed-role", &role)?;
        let retry = f.post(server, &anna, &same)?;
        f.check(
            "the retry is the job as created, with its role",
            retry.status == 200 && retry.json["job"]["model"] == "fake-model",
        )?;
        fs::remove_file(&role)?;
        f.file("removed-role", &role)?;
        let retry = f.post(server, &anna, &same)?;
        expect_status(f, retry, 200, "also when the role is gone")?;

        let submitted = f.post(server, &unsigned, &job_body("s1", "picture", "hi"))?;
        expect_status(f, submitted, 201, "a user without a sign-in can submit")?;
        let ended = f.finished(server, &unsigned, "s1")?;
        f.check(
            "the job ends auth_required",
            ended["status"] == "auth_required",
        )?;
        let why = f.get(server, &unsigned, "/v1/jobs/s1/result")?;
        f.check(
            "its result says so",
            why.status == 422 && why.json["error"]["code"] == "auth_required",
        )
    })
}

fn image_results(f: &mut Fixture<'_>, server: &Server, anna: &User) -> io::Result<()> {
    let manifest = f.get(server, anna, "/v1/jobs/png-1/result")?;
    let image = &manifest.json["images"][0];
    f.check(
        "an image result is a manifest",
        manifest.status == 200
            && image["contentType"] == "image/png"
            && image["url"] == "/v1/jobs/png-1/result/0",
    )?;
    let bytes = f.get(server, anna, "/v1/jobs/png-1/result/0")?;
    f.check(
        "the image bytes with their type",
        bytes.status == 200 && bytes.kind == "image/png" && bytes.body.starts_with(b"\x89PNG"),
    )?;
    let second = f.get(server, anna, "/v1/jobs/png-1/result/1")?;
    expect_status(f, second, 404, "no second image")?;
    let traversal = f.get(server, anna, "/v1/jobs/png-1/result/..%2Frequest.json")?;
    expect_status(
        f,
        traversal,
        404,
        "nothing else of the job folder is served",
    )?;

    let dir = anna.home.with_file_name("jobs").join("png-1");
    let not_images = [
        "request.json",
        "job.json",
        "codex-stderr.log",
        "out-0.png/../request.json",
    ];
    for name in ["final.json", "job.json"] {
        let file = dir.join(name);
        let Some(bytes) = f.file("image-record-before-planting", &file)? else {
            continue;
        };
        let mut stored: Value = serde_json::from_slice(&bytes)?;
        let images = stored["result"]["images"]
            .as_array_mut()
            .ok_or_else(|| io::Error::other(format!("missing result images in {name}")))?;
        images.extend(
            not_images
                .iter()
                .enumerate()
                .map(|(i, file)| json!({ "index": i + 1, "file": file, "bytes": 1 })),
        );
        fs::write(&file, serde_json::to_vec(&stored)?)?;
        f.file("image-record-after-planting", &file)?;
    }
    let request = f.file("image-request", &dir.join("request.json"))?;
    f.check(
        "the job folder holds request.json, which a broken guard would serve",
        request.is_some(),
    )?;
    let request = request.ok_or_else(|| io::Error::other("missing image request"))?;
    let request = String::from_utf8_lossy(&request);
    let snippet: String = request.trim().chars().take(40).collect();
    let manifest = f.get(server, anna, "/v1/jobs/png-1/result")?;
    f.check(
        "the manifest now lists the planted entries",
        manifest.json["images"]
            .as_array()
            .is_some_and(|images| images.len() == 1 + not_images.len()),
    )?;
    for (index, name) in not_images.iter().enumerate() {
        let answer = f.get(
            server,
            anna,
            &format!("/v1/jobs/png-1/result/{}", index + 1),
        )?;
        let text = answer.text();
        f.check(format!("a manifest entry naming {name} is refused (404 not_found) without the file's contents"),
            answer.status == 404 && answer.json["error"]["code"] == "not_found"
            && !text.contains(snippet.as_str()) && !text.contains("a dot"))?;
    }
    let actual = f.get(server, anna, "/v1/jobs/png-1/result/0")?;
    expect_status(f, actual, 200, "the real output image is still served")
}

fn result_refusals(f: &mut Fixture<'_>, server: &Server, anna: &User) -> io::Result<()> {
    for (body, words) in [
        (
            json!({"key":"w1","role":"builder","prompt":"p"}),
            "no repository",
        ),
        (
            json!({"key":"d1","role":"judge","prompt":"p"}),
            "OpenAI API key",
        ),
        (
            json!({"key":"d2","role":"ask","prompt":"p","paid":true}),
            "OpenAI API key",
        ),
        (
            json!({"key":"r1","role":"ask","prompt":"p","resume":"k0"}),
            "work call",
        ),
        (
            json!({"key":"t1","role":"ask","prompt":"p","keepThread":true}),
            "",
        ),
        (
            json!({"key":"i1","role":{"mode":"expert","model":"m","effort":"low"},"prompt":"p"}),
            "inline role",
        ),
        (
            json!({"key":"i2","role":"ask.json","prompt":"p"}),
            "role file",
        ),
        (
            json!({"key":"i3","role":"missing","prompt":"p"}),
            "No role missing",
        ),
        (
            json!({"key":"m2","role":"ask","prompt":"p","images":["AAAA"]}),
            "PNG, JPEG or WebP",
        ),
        (
            json!({"key":"m1","role":"ask","prompt":"p","images": (vec!["iVBORw0KGgo="; 9])}),
            "At most 8",
        ),
        (
            json!({"key":"u1","role":"ask","prompt":"p","other":1}),
            "Unknown field",
        ),
    ] {
        let body = body.to_string();
        let answer = f.post(server, anna, &body)?;
        let error = &answer.json["error"];
        let description: String = body.chars().take(80).collect();
        f.check(
            format!("refused: {description}"),
            answer.status == 400
                && matches!(
                    error["code"].as_str(),
                    Some("bad_request" | "role_not_found" | "role_not_allowed")
                )
                && error["message"]
                    .as_str()
                    .is_some_and(|message| message.contains(words)),
        )?;
    }

    let jobs = anna.home.with_file_name("jobs");
    let mut stored = fs::read_dir(&jobs)?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    stored.retain(|name| !name.starts_with('.'));
    stored.sort_unstable();
    f.observe(
        "stored-after-refusals",
        json!({ "path": jobs, "entries": stored }),
    );
    f.check(
        "nothing was stored for a refused request",
        stored == ["fail-1", "json-1", "png-1", "text-1"],
    )
}

fn result_limits(f: &mut Fixture<'_>, server: &Server, anna: &User) -> io::Result<()> {
    fn refused_for_size(answer: &Answer) -> bool {
        answer.status == 400
            && answer.json["error"]["code"] == "bad_request"
            && answer.json["error"]["message"]
                .as_str()
                .is_some_and(|msg| msg.contains("32 MB"))
    }
    let announced = f.request(
        server,
        anna,
        "POST",
        "/v1/jobs",
        Body::Announced(BODY_LIMIT + 1),
        FINAL_TIMEOUT,
    )?;
    f.check("a length announced over 32 MB is refused before the body is read: 400 bad_request, the limit named",
        refused_for_size(&announced))?;
    let prefix = job_body("big-1", "ask", "p");
    let chunked = f.request(
        server,
        anna,
        "POST",
        "/v1/jobs",
        Body::Chunked {
            prefix: &prefix,
            length: BODY_LIMIT + 1,
        },
        FINAL_TIMEOUT,
    )?;
    f.check(
        "a chunked body whose bytes pass 32 MB is refused: 400 bad_request, the limit named",
        refused_for_size(&chunked),
    )?;
    let absent = f.get(server, anna, "/v1/jobs/big-1")?;
    expect_status(f, absent, 404, "no job was created from it")?;

    let limit = 512 * 1024;
    let at_limit = "a".repeat(limit - 1);
    let accepted = f.post(server, anna, &job_body("at-limit", "ask", &at_limit))?;
    expect_status(f, accepted, 201, "a prompt at the limit is taken")?;
    let over = f.post(
        server,
        anna,
        &job_body("over-limit", "ask", &"a".repeat(limit)),
    )?;
    f.check(
        "one byte over is a 400 of the client",
        over.status == 400 && over.json["error"]["code"] == "bad_request",
    )?;
    let absent = f.get(server, anna, "/v1/jobs/over-limit")?;
    expect_status(f, absent, 404, "the refused key stays free")?;
    let trimmed = f.post(
        server,
        anna,
        &job_body("trimmed", "ask", &format!("{at_limit}   ")),
    )?;
    expect_status(f, trimmed, 201, "trailing whitespace does not count")?;
    let done = f.finished(server, anna, "at-limit")?;
    f.check("the job at the limit ran", done["status"] == "succeeded")
}

#[derive(Default)]
struct Holds(Vec<PathBuf>);

impl Holds {
    fn prompt(&mut self, user: &User, key: &str, prefix: &str) -> String {
        self.0.push(user.home.join(format!("fake-release-{key}")));
        format!("{prefix} HOLD:{key}")
    }

    fn release(&mut self, f: &mut Fixture<'_>, user: &User, key: &str) -> io::Result<()> {
        let marker = user.home.join(format!("fake-release-{key}"));
        fs::write(&marker, "")?;
        self.0.retain(|path| path != &marker);
        f.file("hold-released", &marker)?;
        Ok(())
    }
}

impl Drop for Holds {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            // Release an outstanding turn even when an assertion fails.
            let _ = fs::write(path, "");
        }
    }
}

fn admission(f: &mut Fixture<'_>) -> io::Result<()> {
    let anna = f.user("Anna", true)?;
    let boris = f.user("Boris", true)?;
    f.with_server(&["--max-user-jobs", "1", "--max-jobs", "59"], |f, server| {
        let mut holds = Holds::default();
        let held = job_body("held-1", "ask", &holds.prompt(&anna, "a1", "one"));
        let offered = f.post(server, &anna, &held)?;
        expect_status(f, offered, 201, "the first job is taken")?;
        let second = job_body("a-key-8", "ask", "two");
        let over = f.post(server, &anna, &second)?;
        f.check("over the user's limit: 429 with fixed text", over.status == 429
            && over.json["error"]["code"] == "busy"
            && over.json["error"]["message"] == "You have too many unfinished jobs; wait for one to finish. The key a-key-8 is still free.")?;
        let log = f.stderr(server, "user-limit-log")?;
        f.check("the counts go to the server's log", log.contains("1 unfinished, at most 1"))?;
        let absent = f.get(server, &anna, "/v1/jobs/a-key-8")?;
        expect_status(f, absent, 404, "the refused key stays free")?;
        let retry = f.post(server, &anna, &held)?;
        expect_status(f, retry, 200, "a repeat of the existing key is never refused")?;
        let early = f.get(server, &anna, "/v1/jobs/held-1/result")?;
        f.check("the result of an unfinished job: 409 with its status",
            early.status == 409 && early.json["error"]["code"] == "not_final"
            && matches!(early.json["status"].as_str(), Some("queued" | "running")))?;

        let marker = anna.home.join("fake-entered-a1");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !marker.try_exists()? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "held-1 did not enter the fake"));
            }
            thread::sleep(POLL);
        }
            f.observe("hold-entered", json!({ "path": marker, "exists": true }));
        holds.release(f, &anna, "a1")?;
        let ended = f.finished(server, &anna, "held-1")?;
        f.check("held-1 succeeded", ended["status"] == "succeeded")?;
        let accepted = f.post(server, &anna, &second)?;
        expect_status(f, accepted, 201, "once it finished the key is taken")?;
        f.finished(server, &anna, "a-key-8")?;
        Ok(())
    })?;

    f.with_server(
        &["--max-user-jobs", "73", "--max-jobs", "2"],
        |f, server| {
            let mut holds = Holds::default();
            for key in ["a2", "a3"] {
                let prompt = holds.prompt(&anna, key, key);
                let created = f.post(
                    server,
                    &anna,
                    &job_body(&format!("held-{key}"), "ask", &prompt),
                )?;
                expect_status(f, created, 201, format!("held-{key} taken"))?;
            }
            let busy = f.post(server, &boris, &job_body("b-key-7", "ask", "three"))?;
            let message = &busy.json["error"]["message"];
            f.check(
                "over the server's limit: 429 for another user, fixed text",
                busy.status == 429
                    && message
                        == "The server is busy; try again later. The key b-key-7 is still free.",
            )?;
            let has_no_digits = message.as_str().is_some_and(|text| {
                !text
                    .replacen("b-key-7", "", 1)
                    .bytes()
                    .any(|b| b.is_ascii_digit())
            });
            f.check("no count and no limit in the answer", has_no_digits)?;
            let log = f.stderr(server, "server-limit-log")?;
            f.check(
                "the counts go to the server's log",
                log.contains("2 unfinished on the server, at most 2"),
            )?;
            for key in ["a2", "a3"] {
                holds.release(f, &anna, key)?;
            }
            for key in ["a2", "a3"] {
                f.finished(server, &anna, &format!("held-{key}"))?;
            }
            Ok(())
        },
    )?;

    f.with_server(&["--max-user-jobs", "3"], |f, server| {
        let jobs = anna.home.with_file_name("jobs");
        let broken = ["broken-1", "broken-2", "broken-3"];
        for key in broken {
            let dir = jobs.join(key);
            fs::create_dir(&dir)?;
            let path = dir.join("job.json");
            fs::write(&path, "{")?;
            f.file("unreadable-record", &path)?;
        }
        let next = job_body("next-1", "ask", "one");
        let over = f.post(server, &anna, &next)?;
        expect_status(f, over, 429, "unreadable records count as unfinished")?;
        for key in broken {
            let dir = jobs.join(key);
            fs::remove_dir_all(&dir)?;
            f.file("removed-unreadable-record", &dir.join("job.json"))?;
        }
        let ghost = f.data.join("users").join("ghost-1");
        fs::create_dir_all(&ghost)?;
        let ghost_jobs = ghost.join("jobs");
        fs::write(&ghost_jobs, "not a folder")?;
        f.file("unlistable-jobs", &ghost_jobs)?;
        let unknown = f.post(server, &anna, &next)?;
        f.check(
            "a jobs folder that cannot be listed refuses with 500",
            unknown.status == 500
                && unknown.json["error"]["code"] == "storage_error"
                && unknown.json["error"]["message"]
                    .as_str()
                    .is_some_and(|msg| msg.contains("cannot be counted")),
        )?;
        f.no_paths(&unknown, "the storage error")?;
        let log = f.stderr(server, "unlistable-jobs-log")?;
        f.check(
            "the folder is named only in the server's log",
            !unknown.text().contains("ghost-1") && log.contains("ghost-1"),
        )?;
        let absent = f.get(server, &anna, "/v1/jobs/next-1")?;
        expect_status(f, absent, 404, "the refused key stays free")?;
        fs::remove_file(&ghost_jobs)?;
        f.file("removed-unlistable-jobs", &ghost_jobs)?;
        let accepted = f.post(server, &anna, &next)?;
        expect_status(f, accepted, 201, "then it is taken")?;
        f.finished(server, &anna, "next-1")?;
        Ok(())
    })
}

fn diagnostics(f: &mut Fixture<'_>) -> io::Result<()> {
    let anna = f.user("Anna", true)?;
    let boris = f.user("Boris", true)?;
    let routes = "cannot read /v1/private/auth.json and /health/private/auth.json";
    let raw = format!(
        "Cannot write {} nor {}: denied; {routes}",
        f.data.join("users").display(),
        anna.home.to_string_lossy().replace('\\', "/")
    );
    let said = format!("the model saw {} and {routes}", anna.home.display());
    let now = timestamp()?;
    let private_auth = "cannot read /v1/private/auth.json";
    let stored = [
        (
            "stored-1",
            "failed",
            raw.as_str(),
            json!({
                "result": {"text": said},
                "servers": {"x": {"error": "cannot read /v1/private/servers.json"}},
                "dir": f.data, "root": "/health/private",
            }),
        ),
        (
            "stored-2",
            "limited",
            "cannot read /health/private/auth.json",
            json!({
                "resetsAt": "cannot read /v1/private/reset.json",
            }),
        ),
        ("stored-3", "auth_required", private_auth, json!({})),
        ("stored-4", "timeout", private_auth, json!({})),
        ("stored-5", "unknown", private_auth, json!({})),
        (
            "stored-6",
            "running",
            "x /etc/passwd",
            json!({"finishedAt": null}),
        ),
        (
            "stored-7",
            "limited",
            private_auth,
            json!({"resetsAt": 1760000000}),
        ),
    ];
    let jobs = anna.home.with_file_name("jobs");
    for (key, status, error, extra) in stored {
        let mut job = json!({
            "key": key, "role": "ask", "kind": "text", "mode": "expert", "status": status,
            "error": error, "result": null, "createdAt": now, "finishedAt": now,
        });
        for (field, value) in extra.as_object().expect("stored job overrides are objects") {
            job[field] = value.clone();
        }
        let dir = jobs.join(key);
        fs::create_dir_all(&dir)?;
        let path = dir.join("job.json");
        fs::write(&path, serde_json::to_vec(&job)?)?;
        f.file("stored-job-fixture", &path)?;
    }
    let broken = f.w.roles.join("broken.json");
    fs::write(&broken, "{ not json")?;
    f.file("broken-role-fixture", &broken)?;
    let odd = f.w.roles.join("odd.json");
    fs::write(
        &odd,
        r#"{"mode":"expert","model":"m","effort":"low","colour":"red"}"#,
    )?;
    f.file("odd-role-fixture", &odd)?;
    let account_error = boris.home.join("fake-account-error");
    fs::write(&account_error, "")?;
    f.file("account-error-fixture", &account_error)?;

    f.with_server(&[], |f, server| {
        stored_diagnostics(f, server, &anna, &said, &jobs)?;
        role_diagnostics(f, server, &anna)?;

        let account = f.get(server, &boris, "/v1/account")?;
        f.check(
            "an account Codex cannot read: codex_unavailable",
            account.status == 200
                && account.json["connected"] == false
                && account.json["error"]["code"] == "codex_unavailable"
                && account.json["accounts"][0]["error"]["code"] == "codex_unavailable",
        )?;
        f.clean(&account, "the account")?;
        let login = f.get(server, &boris, "/v1/login")?;
        f.check(
            "the sign-in too",
            login.status == 200
                && login.json["status"] == "none"
                && login.json["error"]["code"] == "codex_unavailable",
        )?;
        f.clean(&login, "the sign-in")?;
        let log = f.stderr(server, "codex-error-log")?;
        f.check(
            "the Codex error is in the server's log",
            log.contains("permission denied") && log.contains("auth.json"),
        )?;
        let unknown = f.get(server, &anna, "/v1/private/auth.json")?;
        f.check(
            "an unknown route: not_found",
            unknown.status == 404 && unknown.json["error"]["code"] == "not_found",
        )?;
        let method = f.request(
            server,
            &anna,
            "PUT",
            "/v1/jobs/stored-1",
            Body::Empty,
            HTTP_TIMEOUT,
        )?;
        f.check(
            "a method the route does not take: method_not_allowed",
            method.status == 405 && method.json["error"]["code"] == "method_not_allowed",
        )
    })
}

fn stored_diagnostics(
    f: &mut Fixture<'_>,
    server: &Server,
    anna: &User,
    said: &str,
    jobs: &Path,
) -> io::Result<()> {
    let reply = f.get(server, anna, "/v1/jobs/stored-1")?;
    let job = &reply.json["job"];
    f.check(
        "a stored failure shows its public code",
        reply.status == 200 && job["status"] == "failed" && job["error"]["code"] == "job_failed",
    )?;
    f.check(
        "the model's own answer is returned as it was given",
        job["result"]["text"] == said,
    )?;
    f.check(
        "the job folder, root and servers stay on the server",
        ["dir", "root", "servers"]
            .iter()
            .all(|key| job.get(*key).is_none()),
    )?;
    let mut shown = reply.json.clone();
    shown["job"]["result"] = Value::Null;
    f.observe("stored-failure-without-answer", shown.clone());
    let shown = Answer {
        status: reply.status,
        kind: reply.kind,
        body: serde_json::to_vec(&shown)?,
        json: shown,
    };
    f.clean(&shown, "stored-1 without the model's answer")?;

    for (key, status, code) in [
        ("stored-1", "failed", "job_failed"),
        ("stored-2", "limited", "limited"),
        ("stored-3", "auth_required", "auth_required"),
        ("stored-4", "timeout", "timeout"),
        ("stored-5", "unknown", "unknown"),
    ] {
        let route = format!("/v1/jobs/{key}");
        let polled = f.get(server, anna, &route)?;
        f.check(
            format!("{key}: {code}"),
            polled.status == 200 && polled.json["job"]["error"]["code"] == code,
        )?;
        if key != "stored-1" {
            f.clean(&polled, &format!("{key} polled"))?;
        }
        let result = f.get(server, anna, &format!("{route}/result"))?;
        f.check(
            format!("{key} result: 422 {code}"),
            result.status == 422
                && result.json["status"] == status
                && result.json["error"]["code"] == code,
        )?;
        f.clean(&result, &format!("{key} result"))?;
    }
    let raw = f.required_file(
        "stored-error-after-polling",
        &jobs.join("stored-1").join("job.json"),
    )?;
    f.check(
        "the job folder keeps the raw text",
        String::from_utf8_lossy(&raw).contains("/v1/private/auth.json"),
    )?;
    let running = f.get(server, anna, "/v1/jobs/stored-6")?;
    f.check(
        "a stored error of a job that is not final is not shown",
        running.json["job"]["status"] == "running"
            && running.json["job"].get("error") == Some(&Value::Null)
            && !running.text().contains("passwd"),
    )?;
    let nonnumeric = f.get(server, anna, "/v1/jobs/stored-2")?;
    f.check(
        "a resetsAt that is not a number is not shown",
        nonnumeric.json["job"].get("resetsAt").is_none(),
    )?;
    let numeric = f.get(server, anna, "/v1/jobs/stored-7")?;
    f.check(
        "a numeric resetsAt is shown",
        numeric.json["job"]["resetsAt"] == 1760000000,
    )
}

fn role_diagnostics(f: &mut Fixture<'_>, server: &Server, anna: &User) -> io::Result<()> {
    for role in ["broken", "odd"] {
        let key = format!("{role}-1");
        let refused = f.post(server, anna, &job_body(&key, role, "p"))?;
        let error = &refused.json["error"];
        f.check(
            format!("a role that cannot load ({role}): role_invalid"),
            refused.status == 400 && error["code"] == "role_invalid" && error["field"] == "role",
        )?;
        f.check(
            "the message names the role",
            error["message"]
                .as_str()
                .is_some_and(|msg| msg.contains(role)),
        )?;
        let mut keys: Vec<_> = error
            .as_object()
            .into_iter()
            .flat_map(|fields| fields.keys().map(String::as_str))
            .collect();
        keys.sort_unstable();
        f.check(
            "the error carries a code, a message and a field, nothing else",
            keys == ["code", "field", "message"],
        )?;
        f.clean(&refused, &format!("role {role}"))?;
        let absent = f.get(server, anna, &format!("/v1/jobs/{key}"))?;
        expect_status(f, absent, 404, "the refused key stays free")?;
    }
    let log = f.stderr(server, "role-error-log")?;
    f.check(
        "the role errors are in the server's log",
        log.contains("is not JSON") && log.contains("Unknown field"),
    )?;
    let effort = f.post(
        server,
        anna,
        r#"{"key":"m-1","role":"ask","prompt":"p","effort":"not-an-effort"}"#,
    )?;
    f.check(
        "a wrong effort: bad_request",
        effort.json["error"]["code"] == "bad_request",
    )?;
    let missing = f.post(server, anna, &job_body("m-2", "gone", "p"))?;
    f.check(
        "a missing role: role_not_found",
        missing.json["error"]["code"] == "role_not_found",
    )
}

// ISO UTC milliseconds, using the same Gregorian conversion as the native fake
// to keep the fixture clock independent of the product and portable across runners.
fn timestamp() -> io::Result<String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let secs = elapsed.as_secs();
    let days = secs / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + if month <= 2 { 1 } else { 0 };
    let (hour, minute, second) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        elapsed.subsec_millis()
    ))
}
