//! Build this differential executable with:
//! cargo test --locked --manifest-path rust/Cargo.toml -p zodchi-e2e --test fake_codex_flow_wire --no-run
//! Run the reported test executable with --ignored --exact pinned_flow_wire.
//! Set ZODCHI_FAKE_CODEX_ORACLE_REPO to an absolute Git checkout containing the Flow pin
//! and ZODCHI_FAKE_CODEX_NODE to the absolute Node v24.19.0 executable. Git must be on PATH.
//! Cargo embeds the sibling native fixture path. Each fixture gets a separate test home.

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

const PIN: &str = "dc4933099c325f84a79ba8d5711fac0c9854dbfd:scripts/e2e/fake-codex-flow.mjs";
const SHA256: &str = "6b23b583149924b01baa576e30151e6588963b0091f74dca118492b23d799d94";
const NODE_VERSION: &str = "v24.19.0";
const TIMEOUT: Duration = Duration::from_secs(10);

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = env::temp_dir().join(format!(
            "zodchi-fake-flow-wire-{}-{nonce}",
            std::process::id()
        ));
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
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "blob", PIN]);
    let bytes = require_success(
        Process::spawn(&mut git).finish(),
        "read exact pinned Git blob",
    );
    let path = root.join("fake-codex-flow.mjs");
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
    Native(&'a Path, &'a Path),
}

struct Home {
    cwd: PathBuf,
    profile: PathBuf,
    codex: PathBuf,
    seeds: BTreeMap<PathBuf, Vec<u8>>,
}

impl Home {
    fn new(root: &Path, name: &str) -> Self {
        let root = root.join(name);
        let home = Self {
            cwd: root.join("workspace with spaces"),
            profile: root.join("profile"),
            codex: root.join("codex home"),
            seeds: BTreeMap::new(),
        };
        for dir in [&home.cwd, &home.profile, &home.codex.join("fake-flow")] {
            fs::create_dir_all(dir).expect("create isolated fixture directory");
        }
        home
    }

    fn seed(&mut self, name: &str, text: &str) {
        fs::write(self.codex.join(name), text).expect("seed synthetic fixture");
        self.seeds.insert(name.into(), text.as_bytes().to_vec());
    }

    fn child(&self, fixture: &Fixture<'_>, args: &[&str]) -> Process {
        let mut command = match fixture {
            Fixture::Node(exe, script) => {
                let mut command = Command::new(exe);
                command.arg(script);
                command
            }
            Fixture::Native(exe, _) => Command::new(exe),
        };
        isolated(&mut command, &self.cwd, &self.profile);
        command.env("CODEX_HOME", &self.codex);
        if let Fixture::Native(_, node) = fixture {
            command.env("ZODCHI_FAKE_CODEX_NODE", node);
        }
        Process::spawn(command.args(args))
    }

    fn receipts(&self, pid: u32, expected: &[Value]) -> Vec<String> {
        assert_eq!(
            fs::read_dir(&self.profile).unwrap().count(),
            0,
            "profile was touched"
        );
        let mut actual = BTreeMap::new();
        for dir in [Path::new(""), Path::new("fake-flow")] {
            for entry in fs::read_dir(self.codex.join(dir)).unwrap() {
                let entry = entry.unwrap();
                let name = dir.join(entry.file_name());
                if name == Path::new("fake-flow") {
                    assert!(entry.file_type().unwrap().is_dir());
                    continue;
                }
                assert!(entry.file_type().unwrap().is_file(), "{name:?}");
                actual.insert(name, fs::read(entry.path()).unwrap());
            }
        }
        let rows = actual.remove(Path::new("fake-turns.jsonl"));
        assert_eq!(actual, self.seeds, "unexpected fixture file changes");
        assert_eq!(rows.is_some(), !expected.is_empty(), "turn log presence");
        let rows = rows.unwrap_or_default();
        let mut normalized = Vec::new();
        for line in rows.split_inclusive(|&byte| byte == b'\n') {
            assert!(line.ends_with(b"\n") && !line.ends_with(b"\r\n"));
            let mut object: Value = serde_json::from_slice(line).expect("parse a turn receipt");
            assert_eq!(object["pid"], pid);
            let at = object["at"].as_str().expect("turn receipt timestamp");
            assert_timestamp(at);
            // The receipts in these cases use integers, strings and objects with known key order.
            assert_eq!(line, format!("{object}\n").as_bytes(), "receipt JSON bytes");
            object["pid"] = json!("<pid>");
            object["at"] = json!("<at>");
            if object["cwd"] == json!(self.cwd) {
                object["cwd"] = json!("<workspace>");
            }
            normalized.push(object.to_string());
        }
        let expected: Vec<_> = expected
            .iter()
            .map(|fields| {
                let mut row = json!({"pid":"<pid>","at":"<at>"});
                row.as_object_mut()
                    .unwrap()
                    .extend(fields.as_object().unwrap().clone());
                row.to_string()
            })
            .collect();
        assert_eq!(normalized, expected, "ordered turn receipts");
        normalized
    }

    fn workspace(&self, files: &[(&str, &[u8])]) -> Workspace {
        let mut expected = Workspace::new();
        for (name, contents) in files {
            let path: PathBuf = name.split('/').collect();
            for parent in path
                .ancestors()
                .skip(1)
                .take_while(|p| !p.as_os_str().is_empty())
            {
                expected.insert(parent.to_owned(), None);
            }
            expected.insert(path, Some(contents.to_vec()));
        }
        let mut actual = Workspace::new();
        read_workspace(&self.cwd, Path::new(""), &mut actual);
        assert_eq!(actual, expected, "workspace files or directories");
        actual
    }
}

type Workspace = BTreeMap<PathBuf, Option<Vec<u8>>>;

fn read_workspace(root: &Path, relative: &Path, files: &mut Workspace) {
    for entry in fs::read_dir(root.join(relative)).unwrap() {
        let entry = entry.unwrap();
        let name = relative.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            files.insert(name.clone(), None);
            read_workspace(root, &name, files);
        } else {
            assert!(kind.is_file(), "unexpected workspace entry {name:?}");
            files.insert(name, Some(fs::read(entry.path()).unwrap()));
        }
    }
}

fn assert_timestamp(at: &str) {
    let bytes = at.as_bytes();
    assert!(
        bytes.len() == 24
            && bytes.iter().enumerate().all(|(index, byte)| match index {
                4 | 7 => *byte == b'-',
                10 => *byte == b'T',
                13 | 16 => *byte == b':',
                19 => *byte == b'.',
                23 => *byte == b'Z',
                _ => byte.is_ascii_digit(),
            }),
        "expected an ISO UTC timestamp with milliseconds: {at}",
    );
    let part = |start: usize, end: usize| at[start..end].parse::<u32>().unwrap();
    assert!((1..=12).contains(&part(5, 7)) && (1..=31).contains(&part(8, 10)));
    assert!(part(11, 13) < 24 && part(14, 16) < 60 && part(17, 19) < 60);
}

#[derive(Debug)]
struct Evidence {
    lines: Vec<Vec<u8>>,
    receipts: Vec<String>,
    workspace: Workspace,
}

fn compare(oracle: &Evidence, native: &Evidence) -> Result<(), &'static str> {
    if native.lines != oracle.lines {
        return Err("ordered wire messages differ");
    }
    if native.receipts != oracle.receipts {
        return Err("ordered turn receipts differ");
    }
    if native.workspace != oracle.workspace {
        return Err("workspace contents differ");
    }
    Ok(())
}

struct Wire {
    process: Process,
    lines: Vec<Vec<u8>>,
}

impl Wire {
    fn new(home: &Home, fixture: &Fixture<'_>) -> Self {
        Self {
            process: home.child(fixture, &["app-server", "--ignored-trailing-arg"]),
            lines: Vec::new(),
        }
    }

    fn send(&mut self, raw: &str) {
        self.process.send(raw.as_bytes());
    }

    fn expect(&mut self, expected: Value) {
        let (line, actual) = self.read(&expected.to_string());
        assert_eq!(actual, expected, "{}", self.process.name);
        self.lines.push(line);
    }

    fn read(&self, expected: &str) -> (Vec<u8>, Value) {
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
        let actual: Value = serde_json::from_slice(&line).expect("parse protocol line");
        (line, actual)
    }

    fn finish(self, home: &Home, receipts: &[Value], code: i32, stderr: &str) -> Evidence {
        self.finish_with_files(home, receipts, code, stderr, &[])
    }

    fn finish_with_files(
        self,
        home: &Home,
        receipts: &[Value],
        code: i32,
        stderr: &str,
        files: &[(&str, &[u8])],
    ) -> Evidence {
        let pid = self.process.child.id();
        let output = self.process.finish();
        assert_eq!(output.code, Some(code), "{output:?}");
        assert!(output.stdout.is_empty(), "unexpected output: {output:?}");
        assert_eq!(output.stderr, stderr.as_bytes(), "{output:?}");
        Evidence {
            lines: self.lines,
            receipts: home.receipts(pid, receipts),
            workspace: home.workspace(files),
        }
    }

    fn reply(&mut self, id: Value, result: Value) {
        self.expect(json!({"id":id,"result":result}));
    }

    fn ack(&mut self, id: Value) {
        self.reply(id, json!({"turn":{"id":"turn-1"}}));
    }

    fn success(&mut self, thread_id: Option<Value>, text: &str) {
        self.expect(agent_message(thread_id.clone(), text));
        self.completed(thread_id);
    }

    fn completed(&mut self, thread_id: Option<Value>) {
        let params = turn_params(
            thread_id,
            "turn",
            json!({"id":"turn-1","status":"completed","durationMs":5}),
        );
        self.expect(json!({"method":"turn/completed","params":params}));
    }

    fn failure(&mut self, thread_id: Option<Value>, error: Value) {
        let params = turn_params(
            thread_id,
            "turn",
            json!({"id":"turn-1","status":"failed","error":error}),
        );
        self.expect(json!({"method":"turn/completed","params":params}));
    }
}

fn agent_message(thread_id: Option<Value>, text: &str) -> Value {
    let params = turn_params(
        thread_id,
        "item",
        json!({"id":"msg-1","type":"agentMessage","text":text}),
    );
    json!({"method":"item/completed","params":params})
}

fn turn_params(thread_id: Option<Value>, name: &str, value: Value) -> Value {
    let mut params = json!({});
    if let Some(thread_id) = thread_id {
        params["threadId"] = thread_id;
    }
    params[name] = value;
    params
}

fn verbs(home: &Home, fixture: &Fixture<'_>) {
    for args in [&["features"][..], &["features", "list"]] {
        let stdout = require_success(home.child(fixture, args).finish(), "features");
        assert_eq!(stdout, b"image_generation\ncode_mode_host\n");
    }
    for args in [&[][..], &["login"], &["unknown", "features"]] {
        let output = home.child(fixture, args).finish();
        assert_eq!(output.code, Some(2), "{output:?}");
        assert!(
            output.stdout.is_empty() && output.stderr.is_empty(),
            "{output:?}"
        );
    }
    home.receipts(0, &[]);
    home.workspace(&[]);
}

fn probes(home: &mut Home, fixture: &Fixture<'_>) -> Evidence {
    let mut wire = Wire::new(home, fixture);
    wire.send(concat!(
        "garbage\n{\"method\":\"initialize\"}\n{\"id\":null,\"method\":\"initialize\"}\n",
        "{\"id\":0,\"method\":\"initial"
    ));
    wire.send(concat!(
        "ize\"}\r\n{\"id\":false,\"method\":\"account/read\"}\r",
        "{\"id\":\"rate\",\"method\":\"account/rateLimits/read\"}\n",
        "{\"id\":-0,\"method\":\"config/read\"}\n",
        "{\"id\":{\"z\":1,\"10\":2,\"2\":3},\"method\":\"mcpServerStatus/list\"}\n",
        "{\"id\":\"start\",\"method\":\"thread/start\"}\n",
        "{\"id\":[],\"method\":\"something/unknown\"}\n",
        "{\"id\":9007199254740993}\n"
    ));
    wire.reply(json!(0), json!({}));
    wire.reply(json!(false), json!({"account":null}));
    wire.reply(json!("rate"), json!({"ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":1},"credits":{"hasCredits":false,"balance":"0"}}}));
    wire.reply(json!(0), json!({"config":{}}));
    wire.reply(
        json!({"2":3,"10":2,"z":1}),
        json!({"data":[],"nextCursor":null}),
    );
    wire.reply(
        json!("start"),
        json!({"thread":{"id":"thread-1"},"approvalPolicy":"never","instructionSources":[]}),
    );
    wire.expect(
        json!({"id":[],"error":{"code":-32601,"message":"fake codex: no something/unknown"}}),
    );
    wire.expect(json!({"id":9007199254740992_u64,"error":{"code":-32601,"message":"fake codex: no undefined"}}));

    home.seed(
        "fake-auth.json",
        "synthetic marker, contents are irrelevant",
    );
    wire.send("{\"id\":\"signed\",\"method\":\"account/read\"}\n");
    wire.reply(json!("signed"), json!({"account":{"type":"chatgpt","email":concat!("tester","@","example.org"),"planType":"plus"}}));
    wire.finish(home, &[], 0, "")
}

fn request_turn(id: Value, thread_id: Option<Value>, input: Value) -> String {
    let params = turn_params(thread_id, "input", input);
    format!(
        "{}\n",
        json!({"id":id,"method":"turn/start","params":params})
    )
}

fn prompt(step: &str, text: &str) -> String {
    format!("Step: {step} (code-package v1, run fixture)\n{text}")
}

fn turn(wire: &mut Wire, id: u32, prompt: &str) {
    wire.send(&request_turn(
        json!(id),
        Some(json!(id)),
        json!([{"text":prompt}]),
    ));
    wire.ack(json!(id));
}

fn answers(home: &mut Home, fixture: &Fixture<'_>) -> Evidence {
    home.seed(
        "fake-flow/review-1.json",
        r#"{"z": 1.0, "10": "ten", "2":"two", "a":{"z":-0,"01":1e-6,"2":2,"a":"é"}, "large":1e21, "flowHang":false}"#,
    );
    home.seed("fake-flow/markers.json", r#"{"flowByPrompt":{"SECOND":{"chosen":"insertion"},"FIRST":{"chosen":"wrong regular"},"10":{"chosen":"wrong index"},"2":{"chosen":"index"}}}"#);
    home.seed(
        "fake-flow/error.json",
        r#"{"flowError":{"message":"fixture failure","detail":{"z":1,"a":2}},"flowWrites":{"must-not-write.txt":"unreachable"},"flowNodeTest":"unreachable.mjs","flowHang":true}"#,
    );
    home.seed("fake-flow/hang.json", r#"{"flowHang":true}"#);

    let mut wire = Wire::new(home, fixture);
    wire.send("{\"id\":\"no-step\",\"method\":\"turn/start\"}\n");
    wire.ack(json!("no-step"));
    wire.failure(
        None,
        json!({"message":"fake codex: no scripted answer for step \"\""}),
    );

    let review = "preamble\nStep: review 1 (code-package v1, run fixture)";
    let marked = prompt("markers", "FIRST SECOND 10 2");
    let request_thread = json!({"ref":[1,false]});
    let resumed = json!(["prior", 42]);
    let batch = format!(
        "{}\n{}{}\n{}{}\n",
        json!({"id":"start","method":"thread/start","params":{"cwd":"synthetic/start","sandbox":"read-only","ephemeral":false,"config":{"z":1,"a":2}}}),
        request_turn(
            json!(1),
            Some(request_thread.clone()),
            json!([{"text":review},{"type":"other"},{"text":7}])
        ),
        json!({"id":"resume","method":"thread/resume","params":{"cwd":null,"threadId":resumed,"sandbox":null,"config":null}}),
        request_turn(json!(2), Some(Value::Null), json!([{"text":marked}])),
        json!({"id":"while-pending","method":"config/read"}),
    );
    // Both turns and the intervening thread change enter stdin in a single write.
    wire.send(&batch);
    wire.reply(json!("start"), json!({"thread":{"id":"thread-1"},"sandbox":"read-only","approvalPolicy":"never","instructionSources":[]}));
    wire.ack(json!(1));
    wire.reply(json!("resume"), json!({"thread":{"id":resumed},"sandbox":null,"approvalPolicy":"never","instructionSources":[]}));
    wire.ack(json!(2));
    wire.reply(json!("while-pending"), json!({"config":{}}));
    wire.success(
        Some(request_thread),
        r#"{"2":"two","10":"ten","z":1,"a":{"2":2,"z":0,"01":0.000001,"a":"é"},"large":1e+21,"flowHang":false}"#,
    );
    wire.success(Some(Value::Null), r#"{"chosen":"index"}"#);

    let insertion = prompt("markers", "FIRST SECOND");
    turn(&mut wire, 3, &insertion);
    wire.success(Some(json!(3)), r#"{"chosen":"insertion"}"#);

    let unmatched = prompt("markers", "no marker present");
    turn(&mut wire, 4, &unmatched);
    wire.failure(
        Some(json!(4)),
        json!({"message":"fake codex: no scripted answer for step \"markers\" matches the prompt"}),
    );

    let missing = prompt("missing", "no file");
    turn(&mut wire, 5, &missing);
    wire.failure(
        Some(json!(5)),
        json!({"message":"fake codex: no scripted answer for step \"missing\""}),
    );

    let fault = prompt("error", "");
    turn(&mut wire, 6, &fault);
    wire.failure(
        Some(json!(6)),
        json!({"message":"fixture failure","detail":{"z":1,"a":2}}),
    );

    let held = prompt("hang", "");
    turn(&mut wire, 7, &held);
    let after_hang = prompt("markers", "SECOND");
    // A later turn's completion is the barrier for the earlier timer.
    turn(&mut wire, 8, &after_hang);
    wire.success(Some(json!(8)), r#"{"chosen":"insertion"}"#);
    wire.send("{\"id\":\"after-hang\",\"method\":\"initialize\"}\n");
    wire.reply(json!("after-hang"), json!({}));

    let mut receipts = vec![
        json!({"step":"","prompt":""}),
        json!({"step":"review 1","prompt":format!("{review}\n\n7"),"cwd":"synthetic/start","ephemeral":false,"config":{"z":1,"a":2}}),
    ];
    for (step, prompt) in [
        ("markers", marked),
        ("markers", insertion),
        ("markers", unmatched),
        ("missing", missing),
        ("error", fault),
        ("hang", held),
        ("markers", after_hang),
    ] {
        receipts
            .push(json!({"step":step,"prompt":prompt,"cwd":null,"resumed":resumed,"config":null}));
    }
    wire.finish(home, &receipts, 0, "")
}

fn pending_eof(home: &mut Home, fixture: &Fixture<'_>) -> Evidence {
    home.seed(
        "fake-flow/eof.json",
        r#"{"would":"complete if stdin stayed open"}"#,
    );
    let text = prompt("eof", "");
    let mut wire = Wire::new(home, fixture);
    let request = request_turn(json!("last"), None, json!([{"text":text}]));
    // Readline delivers this unterminated line in its EOF handler. The synchronous
    // acknowledgement and receipt survive, but the answer timer must be discarded.
    wire.send(request.trim_end_matches('\n'));
    wire.process.close();
    wire.ack(json!("last"));
    wire.finish(home, &[json!({"step":"eof","prompt":text})], 0, "")
}

fn workspace_request(wire: &mut Wire, cwd: &Path, sandbox: &str) {
    wire.send(&format!(
        "{}\n",
        json!({"id":"workspace","method":"thread/start","params":{"sandbox":sandbox,"cwd":cwd}})
    ));
    wire.reply(json!("workspace"), json!({"thread":{"id":"thread-1"},"sandbox":sandbox,"approvalPolicy":"never","instructionSources":[]}));
}

fn checked_success(wire: &mut Wire, home: &Home, id: u32, code: i32, marker: &str) {
    let (line, actual) = wire.read("a scripted writer report with a Node check");
    let text = actual["params"]["item"]["text"].as_str().unwrap();
    let report: Value = serde_json::from_str(text).unwrap();
    let result = report["checks"][1]["result"].as_str().unwrap();
    assert!(
        result.contains(marker),
        "check did not see the scripted write: {result}"
    );
    assert!(
        result.contains("synthetic stderr"),
        "check output was lost: {result}"
    );
    assert!(
        result.contains("fixture with space.mjs"),
        "expected Node test output: {result}"
    );
    assert_eq!(result, result.trim());
    let mut expected = json!({"status":"done","checks":[
        {"command":"already recorded","exitCode":0,"result":"seed"},
        {"command":"node --test fixture with space.mjs","exitCode":code,"result":result}
    ],"summary":"synthetic writer"});
    let thread_id = Some(json!(id));
    assert_eq!(
        line,
        format!(
            "{}\n",
            agent_message(thread_id.clone(), &expected.to_string())
        )
        .as_bytes(),
        "{}",
        wire.process.name,
    );
    let workspace = home.cwd.to_str().unwrap();
    let normalized = result
        .lines()
        .map(|line| {
            let line = line.replace(workspace, "<workspace>");
            // Node's spec reporter includes elapsed time in test labels and summary diagnostics.
            if let Some((label, duration)) = line.rsplit_once(" (") {
                if let Some(duration) = duration.strip_suffix("ms)") {
                    assert!(duration.parse::<f64>().unwrap().is_finite());
                    return format!("{label} (<duration>ms)");
                }
            }
            for label in ["duration_ms:", "duration_ms "] {
                if let Some((prefix, duration)) = line.split_once(label) {
                    assert!(duration.trim().parse::<f64>().unwrap().is_finite());
                    return format!("{prefix}{} <duration>", label.trim_end());
                }
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    expected["checks"][1]["result"] = json!(normalized);
    wire.lines.push(
        format!(
            "{}\n",
            agent_message(thread_id.clone(), &expected.to_string())
        )
        .into_bytes(),
    );
    wire.completed(thread_id);
}

fn checked_workspace(home: &mut Home, fixture: &Fixture<'_>) -> Evidence {
    const TEST: &str = "import fs from 'node:fs';\n\
        const text = fs.readFileSync('nested/message.txt', 'utf8').trim();\n\
        fs.appendFileSync('check-calls.txt', text + '\\n');\n\
        console.log('synthetic stdout ' + text);\n\
        console.error('synthetic stderr');\n\
        if (text === 'second') process.exitCode = 7;\n";
    let checked = |writes: Value| {
        json!({"status":"done","flowWrites":writes,"checks":[
        {"command":"already recorded","exitCode":0,"result":"seed"}
    ],"flowNodeTest":"fixture with space.mjs","summary":"synthetic writer"})
    };
    home.seed(
        "fake-flow/write.json",
        &json!({"flowByPrompt": {
            "INITIAL": checked(json!({
                "nested/message.txt":"first\n",
                "nested/image.bin":{"bytes":[0,255,256,-1,13,10]},
                "obsolete.txt":"delete on second turn",
                "fixture with space.mjs":TEST
            })),
            "REPEAT": checked(json!({
                "nested/./message.txt":"second\n",
                "obsolete.txt":null,
                "nested/missing.txt":null
            })),
            "HOLD": {"flowWrites":{"nested/held.txt":"edit before hang"},"flowHang":true},
            "AFTER": {"status":"done","flowWrites":false,"flowNodeTest":null}
        }})
        .to_string(),
    );

    let mut wire = Wire::new(home, fixture);
    workspace_request(&mut wire, &home.cwd, "workspace-write");
    let initial = prompt("write", "INITIAL");
    turn(&mut wire, 1, &initial);
    checked_success(&mut wire, home, 1, 0, "synthetic stdout first");
    assert_eq!(
        fs::read(home.cwd.join("obsolete.txt")).unwrap(),
        b"delete on second turn"
    );

    let repeat = prompt("write", "REPEAT");
    turn(&mut wire, 2, &repeat);
    checked_success(&mut wire, home, 2, 1, "synthetic stdout second");
    turn(&mut wire, 3, &repeat);
    checked_success(&mut wire, home, 3, 1, "synthetic stdout second");

    let hold = prompt("write", "HOLD");
    turn(&mut wire, 4, &hold);
    let after = prompt("write", "AFTER");
    turn(&mut wire, 5, &after);
    wire.success(
        Some(json!(5)),
        r#"{"status":"done","flowWrites":false,"flowNodeTest":null}"#,
    );

    let receipts = [initial, repeat.clone(), repeat, hold, after]
        .map(|prompt| json!({"step":"write","prompt":prompt,"cwd":"<workspace>"}));
    wire.finish_with_files(
        home,
        &receipts,
        0,
        "",
        &[
            ("check-calls.txt", b"first\nsecond\nsecond\n"),
            ("fixture with space.mjs", TEST.as_bytes()),
            ("nested/message.txt", b"second\n"),
            ("nested/image.bin", &[0, 255, 0, 255, 13, 10]),
            ("nested/held.txt", b"edit before hang"),
        ],
    )
}

fn workspace_guards(root: &Path, native: &Fixture<'_>) {
    let workspace_error = "expected a writable writer fixture workspace";
    for (name, sandbox, outside, script, error) in [
        (
            "read-only",
            "read-only",
            false,
            r#"{"flowWrites":{"would-write.txt":"synthetic"}}"#,
            workspace_error,
        ),
        (
            "read-only-test",
            "read-only",
            false,
            r#"{"flowNodeTest":"would-run.mjs","checks":[]}"#,
            workspace_error,
        ),
        (
            "other-cwd",
            "workspace-write",
            true,
            r#"{"flowWrites":{"would-write.txt":"synthetic"}}"#,
            workspace_error,
        ),
        (
            "escaped-write",
            "workspace-write",
            false,
            r#"{"flowWrites":{"../profile/would-write.txt":"synthetic"}}"#,
            "fixture path outside its workspace",
        ),
        (
            "escaped-test",
            "workspace-write",
            false,
            r#"{"flowNodeTest":"../profile/would-run.mjs","checks":[]}"#,
            "fixture path outside its workspace",
        ),
    ] {
        let mut home = Home::new(root, name);
        home.seed("fake-flow/guard.json", script);
        let mut wire = Wire::new(&home, native);
        let cwd = if outside { &home.profile } else { &home.cwd };
        workspace_request(&mut wire, cwd, sandbox);
        let text = prompt("guard", "");
        turn(&mut wire, 1, &text);
        // Keep stdin open until stdout closes, so EOF cannot cancel the guard.
        let closed = wire.process.stdout.recv_timeout(TIMEOUT);
        assert!(
            matches!(closed, Err(RecvTimeoutError::Disconnected)),
            "{name}: {closed:?}"
        );
        let cwd = if outside {
            json!(cwd)
        } else {
            json!("<workspace>")
        };
        wire.finish(
            &home,
            &[json!({"step":"guard","prompt":text,"cwd":cwd})],
            78,
            &format!("fake codex flow native: out of slice: {error}\n"),
        );
    }
}

#[test]
#[ignore = "requires the independent pinned Node oracle and integrated native Flow fixture"]
fn pinned_flow_wire() {
    let scratch = Scratch::new();
    let native = Path::new(env!("CARGO_BIN_EXE_zodchi-e2e-fake-codex-flow"));
    assert!(
        native.is_file(),
        "missing native Flow fixture at {native:?}"
    );
    let (node, script) = pinned_file(&scratch.0);
    let oracle = Fixture::Node(&node, &script);
    let candidate = Fixture::Native(native, &node);
    let oracle_root = scratch.0.join("oracle");
    let native_root = scratch.0.join("native");
    verbs(&Home::new(&oracle_root, "verbs"), &oracle);
    verbs(&Home::new(&native_root, "verbs"), &candidate);

    type Scenario = fn(&mut Home, &Fixture<'_>) -> Evidence;
    let scenarios: [(&str, Scenario); 5] = [
        ("probes", probes),
        ("answers", answers),
        ("empty-eof", |home, fixture| {
            Wire::new(home, fixture).finish(home, &[], 0, "")
        }),
        ("pending-eof", pending_eof),
        ("checked-workspace", checked_workspace),
    ];
    for (name, run) in scenarios {
        let expected = run(&mut Home::new(&oracle_root, name), &oracle);
        let mut observed = run(&mut Home::new(&native_root, name), &candidate);
        assert_eq!(
            compare(&expected, &observed),
            Ok(()),
            "{name}\nNode: {expected:#?}\nNative: {observed:#?}",
        );
        if name == "answers" {
            // Make the native trace choose the losing marker while keeping valid protocol JSON.
            let line = observed
                .lines
                .iter_mut()
                .find(|line| String::from_utf8_lossy(line).contains(r#"\"chosen\":\"index\""#))
                .expect("the index-priority marker result");
            let changed = String::from_utf8_lossy(line)
                .replace(r#"\"chosen\":\"index\""#, r#"\"chosen\":\"wrong index\""#);
            *line = changed.into_bytes();
            assert_eq!(
                compare(&expected, &observed),
                Err("ordered wire messages differ")
            );
        }
    }
    workspace_guards(&native_root, &candidate);
}
