//! Explicit differential entrypoint for the integrated build. Build with
//! `cargo test --locked --manifest-path rust/Cargo.toml -p zodchi-e2e --test fake_codex_wire --no-run`.
//! Run the reported test executable with `--ignored --exact pinned_gateway_wire` and set
//! `ZODCHI_FAKE_CODEX_ORACLE_REPO` to the independent Git repository containing the pinned
//! commit, and `ZODCHI_FAKE_CODEX_NODE` to the absolute executable path for Node v24.19.0.
//! Git must be on PATH. Cargo embeds the path of the sibling native fixture from this build.

use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PIN: &str = "2ed39929707e66f5ea7874395b7bb20063aaa417:scripts/e2e/fake-codex.mjs";
const SHA256: &str = "6ef8d85a524f0583ef18fb79c7f9a57acc96e89be2fb8b51a853c1f169af78be";
const NODE_VERSION: &str = "v24.19.0";
const RAW_HOME: &str = "codex home//unused/.././";
const TIMEOUT: Duration = Duration::from_secs(10);
const SILENCE: Duration = Duration::from_millis(80);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!("zodchi-fake-wire-{}-{nonce}", std::process::id()));
        fs::create_dir(&path).expect("create isolated wire scratch root");
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("clean up {}: {error}", self.0.display());
        }
    }
}

#[derive(Debug)]
struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

struct Process {
    name: String,
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Receiver<std::io::Result<Vec<u8>>>,
    stderr: Receiver<std::io::Result<Vec<u8>>>,
}

impl Process {
    fn spawn(command: &mut Command) -> Self {
        let name = format!("{:?} {:?}", command.get_program(), command.get_args());
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("start {name}: {error}"));
        let stdin = child.stdin.take();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut err = child.stderr.take().unwrap();
        let (send_out, stdout) = mpsc::channel();
        let (send_err, stderr) = mpsc::channel();
        thread::spawn(move || loop {
            let mut line = Vec::new();
            match out.read_until(b'\n', &mut line) {
                Ok(0) => return,
                Ok(_) => {
                    if send_out.send(Ok(line)).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ = send_out.send(Err(error));
                    return;
                }
            }
        });
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = send_err.send(err.read_to_end(&mut bytes).map(|_| bytes));
        });
        Self {
            name,
            child,
            stdin,
            stdout,
            stderr,
        }
    }

    fn send(&mut self, input: &[u8]) {
        let stdin = self.stdin.as_mut().expect("child stdin still open");
        stdin
            .write_all(input)
            .unwrap_or_else(|error| panic!("send to {}: {error}", self.name));
    }

    fn close(&mut self) {
        self.stdin.take();
    }

    fn finish(mut self) -> Output {
        self.close();
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("poll child exit") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {} to exit",
                self.name
            );
            thread::sleep(Duration::from_millis(5));
        };
        let mut stdout = Vec::new();
        loop {
            match self
                .stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => stdout.extend(line.expect("read child stdout")),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("waiting for {} stdout EOF", self.name),
            }
        }
        let stderr = self
            .stderr
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("waiting for child stderr EOF")
            .expect("read child stderr");
        Output {
            code: status.code(),
            stdout,
            stderr,
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn isolated(command: &mut Command, cwd: &Path, profile: &Path) {
    command.env_clear().current_dir(cwd);
    // Windows loader and host APIs can need these even for an isolated process.
    for key in ["SystemRoot", "WINDIR"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
        command.env(key, profile);
    }
}

fn require_success(output: Output, operation: &str) -> Vec<u8> {
    assert_eq!(output.code, Some(0), "{operation}: {output:?}");
    assert!(output.stderr.is_empty(), "{operation}: {output:?}");
    output.stdout
}

fn pinned_file(root: &Path) -> (PathBuf, PathBuf) {
    let repo = PathBuf::from(
        env::var_os("ZODCHI_FAKE_CODEX_ORACLE_REPO").expect("set the pinned oracle repository"),
    );
    assert!(
        repo.is_absolute() && repo.is_dir(),
        "expected an absolute oracle repository path: {repo:?}"
    );
    let node = PathBuf::from(
        env::var_os("ZODCHI_FAKE_CODEX_NODE").expect("set the pinned Node executable"),
    );
    assert!(
        node.is_absolute() && node.is_file(),
        "expected an absolute Node executable path: {node:?}"
    );
    let mut command = Command::new(&node);
    isolated(&mut command, root, root);
    let version = require_success(
        Process::spawn(command.arg("--version")).finish(),
        "Node --version",
    );
    assert_eq!(
        String::from_utf8(version)
            .unwrap()
            .trim_end_matches(['\r', '\n']),
        NODE_VERSION
    );

    let mut git = Command::new("git");
    isolated(&mut git, root, root);
    git.env("PATH", env::var_os("PATH").expect("Git must be on PATH"));
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "blob", PIN]);
    let bytes = require_success(
        Process::spawn(&mut git).finish(),
        "read exact pinned Git blob",
    );
    let path = root.join("fake-codex.mjs");
    fs::write(&path, bytes).expect("write pinned blob without checkout filters");
    // Use the pinned runtime's built-in crypto on the extracted bytes.
    let mut hash = Command::new(&node);
    isolated(&mut hash, root, root);
    hash.args(["-e", "process.stdout.write(require('node:crypto').createHash('sha256').update(require('node:fs').readFileSync(process.argv[1])).digest('hex'))"])
        .arg(&path);
    let digest = require_success(Process::spawn(&mut hash).finish(), "hash pinned Git blob");
    assert_eq!(digest, SHA256.as_bytes(), "unexpected Node oracle content");
    (node, path)
}

enum Fixture<'a> {
    Node(&'a Path, &'a Path),
    Native(&'a Path),
}

struct Home {
    cwd: PathBuf,
    profile: PathBuf,
    markers: PathBuf,
    raw_home: Option<&'static str>,
}

impl Home {
    fn new(root: &Path, name: &str, raw_home: Option<&'static str>) -> Self {
        let root = root.join(name);
        let cwd = root.join("cwd");
        let profile = root.join("profile");
        let markers = if raw_home.is_some() {
            cwd.join("codex home")
        } else {
            cwd.clone()
        };
        for path in [&cwd, &profile, &markers] {
            fs::create_dir_all(path).unwrap();
        }
        Self {
            cwd,
            profile,
            markers,
            raw_home,
        }
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.markers.join(name), content).unwrap();
    }

    fn child(&self, fixture: &Fixture<'_>, args: &[&str]) -> Process {
        let mut command = match fixture {
            Fixture::Node(exe, script) => {
                let mut command = Command::new(exe);
                command.arg(script);
                command
            }
            Fixture::Native(exe) => Command::new(exe),
        };
        isolated(&mut command, &self.cwd, &self.profile);
        if let Some(raw) = self.raw_home {
            command.env("CODEX_HOME", raw);
        }
        Process::spawn(command.args(args))
    }
}

struct Wire {
    process: Process,
    received: Vec<Vec<u8>>,
}

impl Wire {
    fn new(home: &Home, fixture: &Fixture<'_>) -> Self {
        Self {
            process: home.child(fixture, &["app-server", "--ignored-trailing-arg"]),
            received: Vec::new(),
        }
    }

    fn send(&mut self, input: &str) {
        self.process.send(input.as_bytes());
    }

    fn request(&mut self, id: Value, method: &str, params: Value) {
        let request = json!({"id": id, "method": method, "params": params});
        self.send(&format!("{request}\n"));
    }

    fn expect(&mut self, expected: Value) {
        let line = self
            .process
            .stdout
            .recv_timeout(TIMEOUT)
            .unwrap_or_else(|error| {
                panic!("{} while expecting {expected}: {error}", self.process.name)
            })
            .expect("read protocol line");
        assert!(
            line.ends_with(b"\n") && !line.ends_with(b"\r\n"),
            "expected LF framing: {line:?}"
        );
        let actual: Value = serde_json::from_slice(&line)
            .unwrap_or_else(|error| panic!("parse {}: {error}", String::from_utf8_lossy(&line)));
        assert_eq!(actual, expected, "{}", self.process.name);
        self.received.push(line);
    }

    fn quiet(&self) {
        let result = self.process.stdout.recv_timeout(SILENCE);
        assert!(
            matches!(result, Err(RecvTimeoutError::Timeout)),
            "unexpected output or EOF: {result:?}"
        );
    }

    fn finish(self, code: i32, stderr: &str) -> Vec<Vec<u8>> {
        let output = self.process.finish();
        assert_eq!(output.code, Some(code), "{output:?}");
        assert!(output.stdout.is_empty(), "extra output: {output:?}");
        assert_eq!(output.stderr, stderr.as_bytes(), "{output:?}");
        self.received
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Evidence {
    lines: Vec<Vec<u8>>,
    files: BTreeMap<String, Vec<u8>>,
}

fn valid_timestamp(at: &str) -> bool {
    let bytes = at.as_bytes();
    if bytes.len() != 24
        || !bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            10 => *b == b'T',
            13 | 16 => *b == b':',
            19 => *b == b'.',
            23 => *b == b'Z',
            _ => b.is_ascii_digit(),
        })
    {
        return false;
    }
    let number = |start, end| at[start..end].parse::<u32>().unwrap();
    let year = number(0, 4);
    let month = number(5, 7);
    let max_day = match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    let (day, hour, minute, second) = (
        number(8, 10),
        number(11, 13),
        number(14, 16),
        number(17, 19),
    );
    if year < 1970 || !(1..=max_day).contains(&day) || hour >= 24 || minute >= 60 || second >= 60 {
        return false;
    }
    let leap_days_before = |year| {
        let y = year - 1;
        y / 4 - y / 100 + y / 400
    };
    let days_before_month = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap_adjustment = if month > 2 && leap_days_before(year + 1) > leap_days_before(year) {
        1
    } else {
        0
    };
    let day_of_year = days_before_month[(month - 1) as usize] + day - 1 + leap_adjustment;
    let days = (year - 1970) * 365 + leap_days_before(year) - leap_days_before(1970) + day_of_year;
    let seconds = u64::from(days) * 86_400 + u64::from(hour * 3600 + minute * 60 + second);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    seconds.abs_diff(now) <= 60
}

fn snapshot(
    home: &Home,
    pid: u32,
    lines: Vec<Vec<u8>>,
    expected_turns: &[(&str, bool, bool)],
) -> Evidence {
    let login_id = format!("login-{pid}");
    let login_field = format!(r#""loginId":"{login_id}""#);
    let lines = lines
        .into_iter()
        .map(|line| {
            String::from_utf8(line)
                .unwrap()
                .replace(&login_field, r#""loginId":"<login-id>""#)
                .into_bytes()
        })
        .collect();
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(&home.markers).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        // Thread lifecycle state is a native fixture extension that the pinned oracle predates.
        if name == "fake-thread-state.json" {
            continue;
        }
        let mut bytes = fs::read(entry.path()).unwrap();
        if matches!(name.as_str(), "fake-exited" | "fake-closing") {
            assert_eq!(
                bytes,
                format!("{pid}\n").as_bytes(),
                "exactly one {name} receipt from this child"
            );
            bytes = b"<pid>\n".to_vec();
        } else if name.starts_with("fake-entered-") {
            assert_eq!(
                bytes,
                pid.to_string().as_bytes(),
                "complete entered marker from this child"
            );
            bytes = b"<pid>".to_vec();
        } else if name == "fake-login-started" || name == "fake-login-cancelled" {
            if name == "fake-login-started" {
                assert_eq!(bytes, login_id.as_bytes(), "started marker from this child");
            }
            if bytes == login_id.as_bytes() {
                bytes = b"<login-id>".to_vec();
            }
        } else if name == "fake-turns.jsonl" {
            assert!(!expected_turns.is_empty(), "unexpected turn receipt");
            let rows: Vec<_> = bytes.split_inclusive(|b| *b == b'\n').collect();
            assert_eq!(
                rows.len(),
                expected_turns.len(),
                "one receipt per accepted turn"
            );
            let mut normalized = Vec::new();
            for (row, &(prompt, schema, image)) in rows.into_iter().zip(expected_turns) {
                assert!(row.ends_with(b"\n"));
                let value: Value = serde_json::from_slice(row).unwrap();
                let at = value["at"].as_str().expect("ISO timestamp on turn receipt");
                assert!(valid_timestamp(at), "invalid timestamp: {at}");
                let expected =
                    json!({"pid":pid,"at":at,"prompt":prompt,"schema":schema,"image":image});
                assert_eq!(
                    row,
                    format!("{expected}\n").as_bytes(),
                    "complete turn receipt from this child"
                );
                let normalized_row = json!({"pid":"<pid>","at":"<at>","prompt":prompt,"schema":schema,"image":image});
                normalized.extend_from_slice(format!("{normalized_row}\n").as_bytes());
            }
            bytes = normalized;
        }
        files.insert(name, bytes);
    }
    assert!(files.contains_key("fake-exited"), "close receipt");
    assert_eq!(
        files.contains_key("fake-turns.jsonl"),
        !expected_turns.is_empty(),
        "turn receipt presence"
    );
    assert_eq!(
        fs::read_dir(&home.profile).unwrap().count(),
        0,
        "OS home was touched"
    );
    Evidence { lines, files }
}

fn compare(oracle: &Evidence, native: &Evidence) -> Result<(), &'static str> {
    if native.lines != oracle.lines {
        return Err("ordered wire messages differ");
    }
    if native.files != oracle.files {
        return Err("filesystem receipts differ");
    }
    Ok(())
}

fn success(wire: &mut Wire, thread: Option<Value>, text: &str) {
    successful_item(
        wire,
        thread,
        json!({"id":"msg-1","type":"agentMessage","text":text}),
    );
}

fn successful_item(wire: &mut Wire, thread: Option<Value>, item: Value) {
    let mut params = json!({});
    if let Some(id) = thread {
        params["threadId"] = id;
    }
    let mut item_params = params.clone();
    item_params["item"] = item;
    wire.expect(json!({"method":"item/completed","params":item_params}));
    params["turn"] = json!({"id":"turn-1","status":"completed","durationMs":5});
    wire.expect(json!({"method":"turn/completed","params":params}));
}

fn acknowledge(wire: &mut Wire, id: Value) {
    wire.expect(json!({"id":id,"result":{"turn":{"id":"turn-1"}}}));
}

fn probes(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    wire.send(concat!(
        "garbage\n{\"method\":\"initialize\"}\n",
        "{\"id\":null,\"method\":\"account/logout\"}\n{\"id\":0,\"method\":\"initial"
    ));
    wire.quiet();
    wire.send(concat!("ize\"}\r\n",
        "{\"id\":false,\"method\":\"account/read\"}\n",
        "{\"id\":\"rate\",\"method\":\"account/rateLimits/read\"}\n",
        "{\"id\":-0,\"method\":\"config/read\"}\n",
        "{\"id\":9007199254740993,\"method\":\"mcpServerStatus/list\"}\n",
        "{\"id\":[1.25,1e0,-9007199254740993,1e21,0.000001,\"\\u044f\"],\"method\":\"thread/start\",\"params\":{\"developerInstructions\":false}}\n",
        "{\"id\":{},\"method\":\"thread/start\",\"params\":{\"developerInstructions\":\"Image Job\"}}\n",
        "{\"id\":{\"b\":1,\"2\":2,\"1\":3,\"01\":4},\"method\":\"initialize\"}\n",
        "{\"id\":\"xx\",\"method\":\"thread/resume\"}\n{\"id\":\"no-method\"}\n"));
    wire.expect(json!({"id":0,"result":{}}));
    wire.expect(json!({"id":false,"result":{"account":null}}));
    wire.expect(json!({"id":"rate","result":{"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":1},"credits":{"hasCredits":false,"balance":"0"}}}}));
    wire.expect(json!({"id":0,"result":{"config":{}}}));
    wire.expect(json!({"id":9007199254740992_u64,"result":{"data":[],"nextCursor":null}}));
    for id in [
        json!([1.25, 1, -9007199254740992_i64, 1e21, 0.000001, "я"]),
        json!({}),
    ] {
        wire.expect(json!({"id":id,"result":{"thread":{"id":"thread-1"},"sandbox":"read-only","approvalPolicy":"never","instructionSources":[]}}));
    }
    wire.expect(json!({"id":{"1":3,"2":2,"b":1,"01":4},"result":{}}));
    wire.expect(
        json!({"id":"xx","error":{"code":-32601,"message":"fake codex: no thread/resume"}}),
    );
    wire.expect(
        json!({"id":"no-method","error":{"code":-32601,"message":"fake codex: no undefined"}}),
    );

    home.write("fake-auth.json", "marker contents are irrelevant");
    wire.send("{\"id\":\"signed\",\"method\":\"account/read\"}\n");
    wire.expect(json!({
        "id": "signed",
        "result": {"account": {
            "type": "chatgpt",
            "email": concat!("tester", "@", "example.org"),
            "planType": "plus",
        }},
    }));
    home.write("fake-account-error", "");
    wire.send("{\"id\":\"bad-account\",\"method\":\"account/read\"}");
    wire.process.close();
    let sep = std::path::MAIN_SEPARATOR;
    wire.expect(json!({"id":"bad-account","error":{"code":-32000,"message":format!("cannot read codex home{sep}auth.json: permission denied")}}));
    let evidence = snapshot(home, pid, wire.finish(0, ""), &[]);
    assert_eq!(
        evidence
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["fake-account-error", "fake-auth.json", "fake-exited"]
    );
    evidence
}

fn answers(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let raw = home.raw_home.unwrap_or_default();
    wire.send("{\"id\":1,\"method\":\"turn/start\",\"params\":{\"threadId\":null,\"input\":[{\"text\":\"first\"},{\"type\":\"other\"},{\"text\":7}],\"outputSchema\":[]}}\n");
    acknowledge(&mut wire, json!(1));
    success(
        &mut wire,
        Some(Value::Null),
        &json!({"codexHome":raw}).to_string(),
    );

    let script = "{\"z\":  1,\n \"a\":\"é\"}";
    home.write(
        "fake-answer.json",
        &format!("\u{feff} \t{script}\r\n\u{a0}"),
    );
    wire.send("{\"id\":2,\"method\":\"turn/start\",\"params\":{\"threadId\":\"request-thread\",\"input\":[{\"text\":\"scripted\"}],\"outputSchema\":{}}}\n");
    acknowledge(&mut wire, json!(2));
    success(&mut wire, Some(json!("request-thread")), script);

    wire.send("{\"id\":3,\"method\":\"turn/start\",\"params\":{\"outputSchema\":0}}\n");
    acknowledge(&mut wire, json!(3));
    success(&mut wire, None, &format!("CODEX_HOME={raw}"));
    let evidence = snapshot(
        home,
        pid,
        wire.finish(0, ""),
        &[
            ("first\n\n7", true, false),
            ("scripted", true, false),
            ("", false, false),
        ],
    );
    assert_eq!(
        evidence
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["fake-answer.json", "fake-exited", "fake-turns.jsonl"]
    );
    evidence
}

fn wait_marker(home: &Home, name: &str, expected: &str) {
    let deadline = Instant::now() + TIMEOUT;
    let path = home.markers.join(name);
    loop {
        match fs::read(&path) {
            Ok(bytes) => {
                assert_eq!(bytes, expected.as_bytes(), "atomic publication for {name}");
                return;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("read {}: {error}", path.display()),
        }
        assert!(Instant::now() < deadline, "waiting for {}", path.display());
        thread::sleep(Duration::from_millis(5));
    }
}

fn held(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let held = "HOLD:! HOLD:first_A-9 HOLD:ignored";
    let failed = "FAIL HOLD:failure";
    for (id, prompt, key) in [
        (1, held, "first_A-9"),
        (2, failed, "failure"),
        (3, "HOLD:eof", "eof"),
    ] {
        wire.send(&format!("{}\n", json!({"id":id,"method":"turn/start","params":{"threadId":id,"input":[{"text":prompt}]}})));
        acknowledge(&mut wire, json!(id));
        wait_marker(home, &format!("fake-entered-{key}"), &pid.to_string());
    }
    wire.send("{\"id\":\"while-held\",\"method\":\"initialize\"}\n");
    wire.expect(json!({"id":"while-held","result":{}}));
    wire.quiet();
    home.write("fake-release-failure", "");
    wire.expect(json!({"method":"turn/completed","params":{"threadId":2,"turn":{"id":"turn-1","status":"failed","error":{"message":"boom"}}}}));
    home.write("fake-release-first_A-9", "");
    success(&mut wire, Some(json!(1)), &format!("CODEX_HOME={RAW_HOME}"));
    home.write("fake-release-already", "");
    wire.send(concat!("{\"id\":4,\"method\":\"turn/start\",\"params\":{\"input\":[{\"text\":\"HOLD:already\"}]}}\n",
        "{\"id\":5,\"method\":\"initialize\"}\n"));
    acknowledge(&mut wire, json!(4));
    success(&mut wire, None, &format!("CODEX_HOME={RAW_HOME}"));
    wire.expect(json!({"id":5,"result":{}}));
    let evidence = snapshot(
        home,
        pid,
        wire.finish(0, ""),
        &[
            (held, false, false),
            (failed, false, false),
            ("HOLD:eof", false, false),
            ("HOLD:already", false, false),
        ],
    );
    assert_eq!(
        evidence
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "fake-entered-already",
            "fake-entered-eof",
            "fake-entered-failure",
            "fake-entered-first_A-9",
            "fake-exited",
            "fake-release-already",
            "fake-release-failure",
            "fake-release-first_A-9",
            "fake-turns.jsonl",
        ]
    );
    evidence
}

fn eof(home: &Home, fixture: &Fixture<'_>, request: bool) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    if request {
        // The last line is delivered as stdin closes. Its synchronous acknowledgment survives.
        wire.send("{\"id\":\"eof\",\"method\":\"turn/start\",\"params\":{\"input\":[{\"text\":\"drop timer\"}]}}");
    }
    wire.process.close();
    if request {
        acknowledge(&mut wire, json!("eof"));
    }
    let turns = [("drop timer", false, false)];
    let evidence = snapshot(
        home,
        pid,
        wire.finish(0, ""),
        if request { &turns } else { &[] },
    );
    assert_eq!(evidence.files.len(), if request { 2 } else { 1 });
    evidence
}

fn verbs(root: &Path, fixture: &Fixture<'_>) {
    let home = Home::new(root, "verbs", Some(RAW_HOME));
    for args in [
        &["features"][..],
        &["features", "list"],
        &["features", "unrecognized"],
    ] {
        let output = require_success(home.child(fixture, args).finish(), "features");
        assert_eq!(output, b"image_generation\ncode_mode_host\n");
    }
    for args in [&[][..], &["login"], &["unknown", "features"]] {
        let result = home.child(fixture, args).finish();
        assert_eq!(result.code, Some(2), "{result:?}");
        assert!(
            result.stdout.is_empty() && result.stderr.is_empty(),
            "{result:?}"
        );
    }
    assert_eq!(fs::read_dir(home.markers).unwrap().count(), 0);
}

fn login_reply(wire: &mut Wire, id: &str, login_id: &str) {
    wire.expect(json!({"id":id,"result":{
        "type":"chatgptDeviceCode","loginId":login_id,
        "verificationUrl":"https://example.invalid/device","userCode":"ABCD-1234"
    }}));
}

fn login_completed(home: &Home, wire: &mut Wire, login_id: &str) {
    wire.expect(json!({"method":"account/login/completed","params":{
        "loginId":login_id,"success":true,"error":null
    }}));
    assert_eq!(
        fs::read(home.markers.join("fake-auth.json")).unwrap(),
        b"{}"
    );
}

fn file_names(evidence: &Evidence, expected: &[&str]) {
    assert_eq!(
        evidence
            .files
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        expected
    );
}

fn early_login(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    home.write("fake-login-mode", "\u{feff}\t early \n");
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let login_id = format!("login-{pid}");
    wire.request(json!("start"), "account/login/start", Value::Null);
    login_completed(home, &mut wire, &login_id);
    login_reply(&mut wire, "start", &login_id);
    wait_marker(home, "fake-login-started", &login_id);

    wire.request(json!("signed"), "account/read", Value::Null);
    wire.expect(json!({"id":"signed","result":{"account":{
        "type":"chatgpt","email":concat!("tester", "@", "example.org"),"planType":"plus"
    }}}));
    wire.send(concat!(
        "{\"id\":\"logout\",\"method\":\"account/logout\"}\n",
        "{\"id\":\"again\",\"method\":\"account/logout\"}\n",
        "{\"id\":\"read\",\"method\":\"account/read\"}\n"
    ));
    wire.expect(json!({"id":"logout","result":{}}));
    wire.expect(json!({"id":"again","result":{}}));
    wire.expect(json!({"id":"read","result":{"account":null}}));

    let evidence = snapshot(home, pid, wire.finish(0, ""), &[]);
    file_names(
        &evidence,
        &["fake-exited", "fake-login-mode", "fake-login-started"],
    );
    evidence
}

fn late_login(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let login_id = format!("login-{pid}");
    wire.send(concat!(
        "{\"id\":\"start\",\"method\":\"account/login/start\"}\n",
        "{\"id\":\"read\",\"method\":\"account/read\"}\n",
        "{\"id\":\"cancel\",\"method\":\"account/login/cancel\",\"params\":{\"loginId\":[null,7,\"x\"]}}\n"
    ));
    login_reply(&mut wire, "start", &login_id);
    wire.expect(json!({"id":"read","result":{"account":null}}));
    wire.expect(json!({"id":"cancel","result":{}}));
    wait_marker(home, "fake-login-cancelled", ",7,x");
    login_completed(home, &mut wire, &login_id);

    let evidence = snapshot(home, pid, wire.finish(0, ""), &[]);
    file_names(
        &evidence,
        &[
            "fake-auth.json",
            "fake-exited",
            "fake-login-cancelled",
            "fake-login-started",
        ],
    );
    evidence
}

fn held_login(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    home.write("fake-login-mode", "held");
    home.write("fake-slow-cancel", "");
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let login_id = format!("login-{pid}");
    wire.request(json!("start"), "account/login/start", Value::Null);
    wait_marker(home, "fake-login-started", &login_id);
    wire.quiet();
    wire.request(
        json!("cancel"),
        "account/login/cancel",
        json!({"loginId":login_id}),
    );
    wait_marker(home, "fake-login-cancelled", &login_id);
    wire.request(json!("probe"), "initialize", Value::Null);
    wire.expect(json!({"id":"probe","result":{}}));
    wire.quiet();
    home.write("fake-login-release", "");
    login_reply(&mut wire, "start", &login_id);
    wire.expect(json!({"id":"cancel","result":{}}));

    // An existing release marker makes the next held start reply synchronously.
    wire.send(concat!(
        "{\"id\":\"released\",\"method\":\"account/login/start\"}\n",
        "{\"id\":\"probe\",\"method\":\"initialize\"}\n"
    ));
    login_reply(&mut wire, "released", &login_id);
    wire.expect(json!({"id":"probe","result":{}}));
    let evidence = snapshot(home, pid, wire.finish(0, ""), &[]);
    file_names(
        &evidence,
        &[
            "fake-exited",
            "fake-login-cancelled",
            "fake-login-mode",
            "fake-login-release",
            "fake-login-started",
            "fake-slow-cancel",
        ],
    );
    evidence
}

fn never_login(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    home.write("fake-login-mode", "never");
    home.write("fake-slow-exit", "");
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let login_id = format!("login-{pid}");
    wire.request(json!("start"), "account/login/start", Value::Null);
    login_reply(&mut wire, "start", &login_id);
    wire.request(
        json!("cancel"),
        "account/login/cancel",
        json!({"loginId":0}),
    );
    wire.expect(json!({"id":"cancel","result":{}}));
    wait_marker(home, "fake-login-cancelled", "");
    // Slow EOF gives an erroneously scheduled late completion time to arrive.
    let evidence = snapshot(home, pid, wire.finish(0, ""), &[]);
    file_names(
        &evidence,
        &[
            "fake-closing",
            "fake-exited",
            "fake-login-cancelled",
            "fake-login-mode",
            "fake-login-started",
            "fake-slow-exit",
        ],
    );
    evidence
}

fn slow_eof(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    home.write("fake-slow-exit", "");
    home.write("fake-login-mode", "unrecognized");
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    let login_id = format!("login-{pid}");
    wire.request(
        json!(1),
        "turn/start",
        json!({"input":[{"text":"HOLD:closing"}]}),
    );
    acknowledge(&mut wire, json!(1));
    wait_marker(home, "fake-entered-closing", &pid.to_string());
    wire.send("{\"id\":\"start\",\"method\":\"account/login/start\"}");
    wire.process.close();
    login_reply(&mut wire, "start", &login_id);
    login_completed(home, &mut wire, &login_id);
    assert_eq!(
        fs::read(home.markers.join("fake-closing")).unwrap(),
        format!("{pid}\n").as_bytes()
    );
    home.write("fake-release-closing", "");
    success(&mut wire, None, &format!("CODEX_HOME={RAW_HOME}"));
    let evidence = snapshot(
        home,
        pid,
        wire.finish(0, ""),
        &[("HOLD:closing", false, false)],
    );
    file_names(
        &evidence,
        &[
            "fake-auth.json",
            "fake-closing",
            "fake-entered-closing",
            "fake-exited",
            "fake-login-mode",
            "fake-login-started",
            "fake-release-closing",
            "fake-slow-exit",
            "fake-turns.jsonl",
        ],
    );
    evidence
}

fn image(home: &Home, fixture: &Fixture<'_>) -> Evidence {
    let answer = "{\"scripted\":true}";
    home.write("fake-answer.json", answer);
    let mut wire = Wire::new(home, fixture);
    let pid = wire.process.child.id();
    wire.request(
        json!("image"),
        "thread/start",
        json!({"developerInstructions":["an image job"]}),
    );
    wire.expect(json!({"id":"image","result":{"thread":{"id":"thread-1"},"sandbox":"read-only","approvalPolicy":"never","instructionSources":[]}}));
    wire.request(
        json!(1),
        "turn/start",
        json!({
            "threadId":"request-image","input":[{"text":"dot"}],"outputSchema":{}
        }),
    );
    acknowledge(&mut wire, json!(1));
    successful_item(
        &mut wire,
        Some(json!("request-image")),
        json!({
            "id":"img-1","type":"imageGeneration","status":"completed",
            "result":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ",
            "revisedPrompt":"a dot","generationId":"gen-1"
        }),
    );

    wire.request(json!(2), "turn/start", json!({"input":[{"text":"FAIL"}]}));
    acknowledge(&mut wire, json!(2));
    wire.expect(json!({"method":"turn/completed","params":{"turn":{
        "id":"turn-1","status":"failed","error":{"message":"boom"}
    }}}));

    wire.request(
        json!(3),
        "turn/start",
        json!({
            "input":[{"text":"HOLD:reset"}],"outputSchema":{}
        }),
    );
    acknowledge(&mut wire, json!(3));
    wait_marker(home, "fake-entered-reset", &pid.to_string());
    wire.request(
        json!("text"),
        "thread/start",
        json!({"developerInstructions":[]}),
    );
    wire.expect(json!({"id":"text","result":{"thread":{"id":"thread-1"},"sandbox":"read-only","approvalPolicy":"never","instructionSources":[]}}));
    home.write("fake-release-reset", "");
    success(&mut wire, None, answer);
    let evidence = snapshot(
        home,
        pid,
        wire.finish(0, ""),
        &[
            ("dot", true, true),
            ("FAIL", false, true),
            ("HOLD:reset", true, true),
        ],
    );
    file_names(
        &evidence,
        &[
            "fake-answer.json",
            "fake-entered-reset",
            "fake-exited",
            "fake-release-reset",
            "fake-turns.jsonl",
        ],
    );
    evidence
}

#[test]
#[ignore = "requires the independent pinned Node oracle and integrated native fixture"]
fn pinned_gateway_wire() {
    let scratch = Scratch::new();
    let native = Path::new(env!("CARGO_BIN_EXE_zodchi-e2e-fake-codex"));
    assert!(
        native.is_file(),
        "missing integrated native fixture at {native:?}"
    );
    let (node, script) = pinned_file(&scratch.0);
    let oracle = Fixture::Node(&node, &script);
    let candidate = Fixture::Native(native);
    let oracle_root = scratch.0.join("oracle");
    let native_root = scratch.0.join("native");
    verbs(&oracle_root, &oracle);
    verbs(&native_root, &candidate);

    type Scenario = fn(&Home, &Fixture<'_>) -> Evidence;
    let cases: [(&str, Option<&str>, Scenario); 12] = [
        ("probes", Some(RAW_HOME), probes),
        ("answers", Some(RAW_HOME), answers),
        ("absent-home", None, answers),
        ("held", Some(RAW_HOME), held),
        ("empty-eof", Some(RAW_HOME), |home, fixture| {
            eof(home, fixture, false)
        }),
        ("pending-eof", Some(RAW_HOME), |home, fixture| {
            eof(home, fixture, true)
        }),
        ("early-login", Some(RAW_HOME), early_login),
        ("late-login", Some(RAW_HOME), late_login),
        ("held-login", Some(RAW_HOME), held_login),
        ("never-login", Some(RAW_HOME), never_login),
        ("slow-eof", Some(RAW_HOME), slow_eof),
        ("image", Some(RAW_HOME), image),
    ];
    for (name, home, run) in cases {
        let expected = run(&Home::new(&oracle_root, name, home), &oracle);
        let mut observed = run(&Home::new(&native_root, name, home), &candidate);
        assert_eq!(
            compare(&expected, &observed),
            Ok(()),
            "{name}\nNode: {expected:#?}\nNative: {observed:#?}"
        );
        if name == "probes" {
            // Exercise the same comparator on a real reply with an explicit null field removed.
            let line = observed
                .lines
                .iter_mut()
                .find(|line| line.windows(10).any(|w| w == b"nextCursor"))
                .unwrap();
            let mut changed: Value = serde_json::from_slice(line).unwrap();
            assert_eq!(
                changed["result"]
                    .as_object_mut()
                    .unwrap()
                    .remove("nextCursor"),
                Some(Value::Null)
            );
            *line = format!("{changed}\n").into_bytes();
            assert_eq!(
                compare(&expected, &observed),
                Err("ordered wire messages differ")
            );
        }
        if name == "held" {
            assert!(observed.files.remove("fake-entered-first_A-9").is_some());
            assert_eq!(
                compare(&expected, &observed),
                Err("filesystem receipts differ")
            );
        }
    }
}
