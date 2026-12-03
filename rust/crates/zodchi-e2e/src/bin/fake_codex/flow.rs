use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    env, fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[path = "transport.rs"]
mod transport;

const TURN_DELAY: Duration = Duration::from_millis(10);

pub enum Error {
    OutOfSlice(&'static str),
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct Flow<W> {
    home: PathBuf,
    stdout: W,
    thread_request: Value,
    pending: VecDeque<Turn>,
    transport: transport::Transport,
}

struct Turn {
    thread_id: Option<Value>,
    prompt: String,
    step: String,
    due: Instant,
}

enum Input {
    Lines(Vec<Vec<u8>>),
    Eof(Vec<u8>),
}

pub fn run() -> Result<(), Error> {
    let home = fixture_home()?;
    if env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--fixture-check-gate")) {
        return Ok(transport::check_gate(&home)?);
    }
    let transport = transport::Transport::load(&home)?;
    let (send, input) = mpsc::channel();
    thread::spawn(move || {
        if let Err(error) = read_input(io::stdin().lock(), &send) {
            let _ = send.send(Err(error));
        }
    });
    let mut flow = Flow {
        home,
        stdout: io::stdout().lock(),
        thread_request: Value::Null,
        pending: VecDeque::new(),
        transport,
    };
    let mut release_poll = Instant::now();
    loop {
        // Poll fixture markers alongside stdin and the normal turn timer so a held
        // completion does not block requests or keep the process alive after EOF.
        if flow.transport.needs_poll() && Instant::now() >= release_poll {
            for message in flow.transport.poll()? {
                flow.send(message)?;
            }
            release_poll = Instant::now() + transport::POLL;
        }
        let due = flow
            .pending
            .front()
            .map(|turn| turn.due)
            .into_iter()
            .chain(flow.transport.needs_poll().then_some(release_poll))
            .min();
        let received = match due {
            Some(due) => input.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => input.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(Ok(Input::Lines(lines))) => {
                // A readline data callback dispatches all its lines before returning to timers.
                for line in lines {
                    flow.request(&line)?;
                }
            }
            Ok(Ok(Input::Eof(last_line))) => {
                if !last_line.is_empty() {
                    flow.request(&last_line)?;
                }
                return Ok(());
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("stdin reader disconnected before EOF").into());
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some(turn) = flow.pending.pop_front_if(|turn| turn.due <= Instant::now()) {
                    flow.finish(turn)?;
                }
            }
        }
    }
}

// Require an explicit fixture home to avoid a fallback to the caller's cwd or profile.
fn fixture_home() -> Result<PathBuf, Error> {
    const SUBJECT: &str = "expected an isolated CODEX_HOME";
    let home = env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .ok_or(Error::OutOfSlice(SUBJECT))?;
    let home = std::path::absolute(home)?;
    if !is_fixture_home(&home) {
        return Err(Error::OutOfSlice(SUBJECT));
    }
    let home = fs::canonicalize(home)?;
    if !home.is_dir() || !is_fixture_home(&home) {
        return Err(Error::OutOfSlice(SUBJECT));
    }
    Ok(home)
}

fn is_fixture_home(path: &Path) -> bool {
    if path.parent().is_none()
        || path.components().any(|part| {
            part.as_os_str().eq_ignore_ascii_case(".codex") || part == Component::ParentDir
        })
    {
        return false;
    }
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    ) {
        return false;
    }
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(env::var_os)
        .all(|profile| path != Path::new(&profile))
}

fn read_input(mut input: impl Read, send: &Sender<io::Result<Input>>) -> io::Result<()> {
    let mut buf = [0; 8192];
    let mut line = Vec::new();
    let mut after_cr = false;
    loop {
        let read = input.read(&mut buf)?;
        if read == 0 {
            let _ = send.send(Ok(Input::Eof(line)));
            return Ok(());
        }
        let mut lines = Vec::new();
        for &byte in &buf[..read] {
            match byte {
                b'\n' if after_cr => {}
                b'\n' | b'\r' => lines.push(std::mem::take(&mut line)),
                _ => line.push(byte),
            }
            after_cr = byte == b'\r';
        }
        if !lines.is_empty() && send.send(Ok(Input::Lines(lines))).is_err() {
            return Ok(());
        }
    }
}

impl<W: Write> Flow<W> {
    fn send(&mut self, message: Value) -> Result<(), Error> {
        write_message(&mut self.stdout, &message)?;
        self.stdout.write_all(b"\n")?;
        self.stdout.flush()?;
        Ok(())
    }

    fn request(&mut self, line: &[u8]) -> Result<(), Error> {
        let Ok(message) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) else {
            return Ok(());
        };
        let Some(id) = message.get("id").filter(|id| !id.is_null()) else {
            return Ok(());
        };
        let params = &message["params"];
        let method = message.get("method");
        if method.and_then(Value::as_str) == Some("thread/delete") {
            let thread_id = params["threadId"].as_str().unwrap_or("");
            let mut state = self.thread_state()?;
            self.observe_deletion(thread_id)?;
            if self.home.join("fake-thread-delete-error").exists() {
                return self.send(json!({"id": id, "error": {"code": -32603, "message": "fixture deletion failed"}}));
            }
            if self.home.join("fake-thread-delete-unknown").exists() {
                return self.send(
                    json!({"id": id, "error": {"code": -32601, "message": "unknown method"}}),
                );
            }
            if state[thread_id] != "live" {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("no rollout found for thread id {thread_id}")}}));
            }
            state[thread_id] = json!("deleted");
            self.write_thread_state(&state)?;
            return self.send(json!({"id": id, "result": {}}));
        }
        if method.and_then(Value::as_str) == Some("thread/resume") {
            let thread_id = params["threadId"].as_str().unwrap_or("");
            if self.thread_state()?[thread_id] == "deleted" {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("no rollout found for thread id {thread_id}")}}));
            }
        }
        if let Some(
            verb @ ("thread/start" | "thread/resume" | "thread/archive" | "thread/unarchive"),
        ) = method.and_then(Value::as_str)
        {
            let thread_id = params["threadId"].as_str().unwrap_or("thread-1");
            let archived = self.thread_archived(thread_id)?;
            if matches!(verb, "thread/archive" | "thread/unarchive")
                || self.home.join("fake-thread-events.jsonl").exists()
            {
                self.observe_thread(verb, thread_id)?;
            }
            if verb == "thread/resume" && archived {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("session {thread_id} is archived. Run `codex unarchive {thread_id}` to unarchive it first.")}}));
            }
        }
        let result = match method.and_then(Value::as_str) {
            Some("initialize") => json!({}),
            Some("account/read") => {
                let signed_in = fs::symlink_metadata(self.home.join("fake-auth.json"))
                    .is_ok_and(|metadata| !is_link(&metadata));
                let account = if signed_in {
                    json!({"type": "chatgpt", "email": concat!("tester", "@", "example.org"), "planType": "plus"})
                } else {
                    Value::Null
                };
                json!({"account": account})
            }
            Some("account/rateLimits/read") => json!({"ordinaryUsageAllowed": true,
                "rateLimits": {"primary": {"usedPercent": 1}, "credits": {"hasCredits": false, "balance": "0"}}}),
            Some("config/read") => json!({"config": {}}),
            Some("thread/archive") => json!({}),
            Some("thread/unarchive") => json!({"thread": {"id": params["threadId"]}}),
            Some(verb @ ("thread/start" | "thread/resume")) => {
                if verb == "thread/start"
                    && params["model"].as_str() == Some("unsupported-model")
                    && self.home.join("fake-reject-unsupported-model").is_file()
                {
                    fs::write(
                        self.home.join("fake-unsupported-model-observed"),
                        b"thread/start\n",
                    )?;
                    return self.send(json!({"id": id, "error": {
                        "code": -32602, "message": "unsupported model"
                    }}));
                }
                self.thread_request = params.clone();
                let thread_id = &params["threadId"];
                let id = if truthy(thread_id) {
                    thread_id.clone()
                } else if params["ephemeral"] != true
                    && self.home.join("fake-unique-threads").exists()
                {
                    let count = self
                        .thread_state()?
                        .as_object()
                        .map_or(0, |state| state.len())
                        + 1;
                    json!(format!("thread-{count}"))
                } else {
                    json!("thread-1")
                };
                if verb == "thread/start" && params["ephemeral"] != true {
                    let mut state = self.thread_state()?;
                    state[id.as_str().unwrap_or("")] = json!("live");
                    self.write_thread_state(&state)?;
                }
                let mut result = json!({"thread": {"id": id}});
                copy_field(&mut result, "sandbox", params, "sandbox");
                result["approvalPolicy"] = json!("never");
                result["instructionSources"] = json!([]);
                result
            }
            Some("mcpServerStatus/list") => json!({"data": [], "nextCursor": null}),
            Some("turn/start") => {
                self.send(json!({"id": id, "result": {"turn": {"id": "turn-1"}}}))?;
                return self.start(params);
            }
            _ => {
                let method = method.map_or_else(|| "undefined".into(), js_string);
                return self.send(json!({"id": id, "error": {"code": -32601,
                    "message": format!("fake codex: no {method}")}}));
            }
        };
        self.send(json!({"id": id, "result": result}))
    }

    fn thread_state(&self) -> Result<Value, Error> {
        let path = self.home.join("fake-thread-state.json");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || is_link(&metadata) => Err(Error::OutOfSlice(
                "expected a regular fake-thread-state.json",
            )),
            Ok(_) => Ok(serde_json::from_slice(&fs::read(path)?).unwrap_or_else(|_| json!({}))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
            Err(error) => Err(error.into()),
        }
    }

    fn write_thread_state(&self, state: &Value) -> Result<(), Error> {
        let _ = self.thread_state()?;
        fs::write(self.home.join("fake-thread-state.json"), state.to_string())?;
        Ok(())
    }

    fn observe_deletion(&self, thread_id: &str) -> Result<(), Error> {
        let path = self.home.join("fake-thread-deletions.jsonl");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
                return Err(Error::OutOfSlice(
                    "expected a regular fake-thread-deletions.jsonl",
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(
            file,
            "{}",
            json!({"method": "thread/delete", "threadId": thread_id})
        )?;
        Ok(())
    }

    fn thread_archived(&self, thread_id: &str) -> Result<bool, Error> {
        let path = self.home.join("fake-thread-events.jsonl");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
                return Err(Error::OutOfSlice(
                    "expected a regular fake-thread-events.jsonl",
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        let mut archived = false;
        for row in contents
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        {
            if row["threadId"] == thread_id {
                match row["method"].as_str() {
                    Some("thread/archive") => archived = true,
                    Some("thread/unarchive") => archived = false,
                    _ => {}
                }
            }
        }
        Ok(archived)
    }

    fn observe_thread(&self, method: &str, thread_id: &str) -> Result<(), Error> {
        let path = self.home.join("fake-thread-events.jsonl");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
                return Err(Error::OutOfSlice(
                    "expected a regular fake-thread-events.jsonl",
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{}", json!({"method": method, "threadId": thread_id}))?;
        Ok(())
    }

    fn start(&mut self, params: &Value) -> Result<(), Error> {
        let input = &params["input"];
        let prompt = if truthy(input) {
            input
                .as_array()
                .ok_or_else(|| io::Error::other("expected an input array"))?
                .iter()
                .map(|item| {
                    let text = &item["text"];
                    if truthy(text) {
                        js_string(text)
                    } else {
                        String::new()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        let legacy_step = step_name(&prompt);
        let step =
            if legacy_step.is_empty() && self.home.join("fake-enable-repair-steps").is_file() {
                repair_fixture_step(&prompt).unwrap_or_default()
            } else {
                legacy_step
            }
            .to_owned();
        let mut receipt =
            json!({"pid": std::process::id(), "at": timestamp(), "step": step, "prompt": prompt});
        for (field, source) in [
            ("cwd", "cwd"),
            ("resumed", "threadId"),
            ("ephemeral", "ephemeral"),
            ("config", "config"),
        ] {
            copy_field(&mut receipt, field, &self.thread_request, source);
        }
        let mut row = Vec::new();
        write_message(&mut row, &receipt)?;
        row.push(b'\n');
        let path = self.home.join("fake-turns.jsonl");
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.is_file() || is_link(&metadata) => {
                return Err(Error::OutOfSlice("expected a regular fake-turns.jsonl"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(&row)?;
        self.transport.turn_started(&step);
        self.pending.push_back(Turn {
            thread_id: params.get("threadId").cloned(),
            prompt,
            step,
            due: Instant::now() + TURN_DELAY,
        });
        Ok(())
    }

    fn answer(&self, step: &str) -> Result<Option<Value>, Error> {
        if step.is_empty() {
            return Ok(None);
        }
        let name = format!("{}.json", step.replace(' ', "-"));
        let path = Path::new(&name);
        if path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
            || (cfg!(windows) && name.contains(':'))
        {
            return Err(Error::OutOfSlice("scripted answer path outside fake-flow"));
        }
        let directory = self.home.join("fake-flow");
        let answer = match fs::canonicalize(directory.join(path)) {
            Ok(answer) => answer,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !answer.starts_with(directory) || !answer.is_file() {
            return Err(Error::OutOfSlice(
                "expected a regular scripted answer inside fake-flow",
            ));
        }
        let bytes = fs::read(answer)?;
        let result =
            serde_json::from_str(&String::from_utf8_lossy(&bytes)).map_err(io::Error::other)?;
        Ok(Some(result))
    }

    fn finish(&mut self, turn: Turn) -> Result<(), Error> {
        let step = &turn.step;
        let mut params = json!({});
        if let Some(id) = turn.thread_id {
            params["threadId"] = id;
        }
        let Some(mut result) = self.answer(step)? else {
            return self.fail(step, params, json!({"message": no_answer(step)}));
        };
        if truthy(&result["flowByPrompt"]) {
            let Some(answer) = matching_answer(&result["flowByPrompt"], &turn.prompt) else {
                return self.fail(
                    step,
                    params,
                    json!({"message": format!("{} matches the prompt", no_answer(step))}),
                );
            };
            result = answer;
        }
        if result.is_null() {
            return Err(io::Error::other("expected a non-null scripted answer").into());
        }
        if truthy(&result["flowError"]) {
            return self.fail(step, params, result["flowError"].take());
        }
        if truthy(&result["flowWrites"]) || truthy(&result["flowNodeTest"]) {
            let workspace = self.writable_workspace()?;
            let fields = result.as_object_mut().expect("scripted workspace answer");
            if let Some(writes) = fields.get("flowWrites").filter(|value| truthy(value)) {
                apply_writes(&workspace, writes)?;
                fields.shift_remove("flowWrites");
            }
            if let Some(test) = fields.get("flowNodeTest").filter(|value| truthy(value)) {
                let check = node_check(&workspace, test)?;
                let checks = fields
                    .get_mut("checks")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| io::Error::other("expected a checks array for flowNodeTest"))?;
                checks.push(check);
                fields.shift_remove("flowNodeTest");
            }
        }
        if truthy(&result["flowHang"]) {
            return Ok(());
        }
        let mut text = Vec::new();
        write_message(&mut text, &result)?;
        let text = String::from_utf8(text).expect("JSON serialization is UTF-8");
        let mut item = params.clone();
        item["item"] = json!({"id": "msg-1", "type": "agentMessage", "text": text});
        self.send(json!({"method": "item/completed", "params": item}))?;
        params["turn"] = json!({"id": "turn-1", "status": "completed", "durationMs": 5});
        self.complete(step, params)
    }

    fn fail(&mut self, step: &str, mut params: Value, error: Value) -> Result<(), Error> {
        params["turn"] = json!({"id": "turn-1", "status": "failed", "error": error});
        self.complete(step, params)
    }

    fn complete(&mut self, step: &str, params: Value) -> Result<(), Error> {
        let message = json!({"method": "turn/completed", "params": params});
        if let Some(message) = self.transport.completion(step, message)? {
            self.send(message)?;
        }
        Ok(())
    }

    fn writable_workspace(&self) -> Result<PathBuf, Error> {
        const SUBJECT: &str = "expected a writable writer fixture workspace";
        if self.thread_request["sandbox"] != "workspace-write" {
            return Err(Error::OutOfSlice(SUBJECT));
        }
        let requested = self.thread_request["cwd"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or(Error::OutOfSlice(SUBJECT))?;
        let launch_cwd = env::current_dir()?;
        let workspace = fs::canonicalize(&launch_cwd)?;
        // The launcher chooses the disposable cwd. A thread request may only opt in to that cwd.
        if fs::canonicalize(requested)? != workspace
            || !is_fixture_home(&launch_cwd)
            || !is_fixture_home(&workspace)
            || workspace.starts_with(&self.home)
            || self.home.starts_with(&workspace)
        {
            return Err(Error::OutOfSlice(SUBJECT));
        }
        Ok(workspace)
    }
}

fn workspace_relative(name: &str) -> Result<PathBuf, Error> {
    const SUBJECT: &str = "fixture path outside its workspace";
    let mut path = PathBuf::new();
    for part in Path::new(name).components() {
        match part {
            Component::Normal(name) => {
                let text = name.to_string_lossy();
                if cfg!(windows) && (text.contains(':') || text.ends_with(['.', ' '])) {
                    return Err(Error::OutOfSlice(SUBJECT));
                }
                path.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return Err(Error::OutOfSlice(SUBJECT)),
        }
    }
    if path.as_os_str().is_empty() {
        return Err(Error::OutOfSlice(SUBJECT));
    }
    Ok(path)
}

fn workspace_file(
    workspace: &Path,
    relative: &Path,
    create_parents: bool,
) -> Result<(PathBuf, Option<fs::Metadata>), Error> {
    const SUBJECT: &str = "expected a regular file inside the fixture workspace";
    let mut target = workspace.to_owned();
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        target.push(part);
        let leaf = parts.peek().is_none();
        match fs::symlink_metadata(&target) {
            Ok(metadata) => {
                if is_link(&metadata)
                    || (leaf && !metadata.is_file())
                    || (!leaf && !metadata.is_dir())
                {
                    return Err(Error::OutOfSlice(SUBJECT));
                }
                if leaf {
                    return Ok((target, Some(metadata)));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if leaf {
                    return Ok((target, None));
                }
                if create_parents {
                    fs::create_dir(&target)?;
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    unreachable!("workspace-relative paths have a filename")
}

fn apply_writes(workspace: &Path, writes: &Value) -> Result<(), Error> {
    let entries = writes
        .as_object()
        .ok_or_else(|| io::Error::other("expected a flowWrites object"))?;
    for (name, data) in ordered_fields(entries) {
        let relative = workspace_relative(name)?;
        let (target, existing) = workspace_file(workspace, &relative, true)?;
        if data.is_null() {
            if existing.is_some() {
                fs::remove_file(target)?;
            }
            continue;
        }
        let bytes;
        let contents = if let Some(text) = data.as_str() {
            text.as_bytes()
        } else {
            bytes = data["bytes"]
                .as_array()
                .ok_or_else(|| {
                    io::Error::other("expected a flowWrites string, null or bytes array")
                })?
                .iter()
                // Buffer.from(array) truncates and wraps numbers to one byte.
                .map(|byte| match byte {
                    Value::Bool(value) => u8::from(*value),
                    _ => js_string(byte)
                        .trim()
                        .parse::<f64>()
                        .map_or(0, |number| (number.trunc() % 256.0) as i16 as u8),
                })
                .collect::<Vec<_>>();
            &bytes
        };
        replace_file(&target, existing, contents)?;
    }
    Ok(())
}

fn replace_file(target: &Path, existing: Option<fs::Metadata>, data: &[u8]) -> io::Result<()> {
    if existing
        .as_ref()
        .is_some_and(|file| file.permissions().readonly())
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "fixture file is read-only",
        ));
    }
    // Replace the directory entry so an existing hard link cannot redirect a write.
    let (temporary, mut file) = (0..)
        .find_map(|index| {
            let path =
                target.with_file_name(format!(".fake-flow-{}-{index}.tmp", std::process::id()));
            match fs::File::create_new(&path) {
                Ok(file) => Some(Ok((path, file))),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .expect("temporary filename search")?;
    let written = file.write_all(data).and_then(|()| match existing {
        Some(metadata) => file.set_permissions(metadata.permissions()),
        None => Ok(()),
    });
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, target));
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn node_check(workspace: &Path, test: &Value) -> Result<Value, Error> {
    let name = test
        .as_str()
        .filter(|name| !name.starts_with('-') && !name.contains(['*', '?', '[', ']', '{', '}']))
        .ok_or(Error::OutOfSlice("expected a fixture Node test file"))?;
    let relative = workspace_relative(name)?;
    workspace_file(workspace, &relative, false)?;
    let file = if Path::new(name)
        .components()
        .any(|part| part == Component::ParentDir)
    {
        Path::new(".").join(relative)
    } else {
        PathBuf::from(name)
    };
    // Keep Node's spawnSync timeout, output decoding, and error reporting for this Node-only check.
    const CHECK: &str = r#"
const { spawnSync } = require('node:child_process');
const [file, name] = process.argv.slice(1);
const check = spawnSync(process.execPath, ['--test', file], {
  encoding: 'utf8', timeout: 15000, windowsHide: true,
});
process.stdout.write(JSON.stringify({
  command: 'node --test ' + name, exitCode: check.status,
  result: [check.stdout, check.stderr, check.error?.message].filter(Boolean).join('\n').trim(),
}));
"#;
    let node = env::var_os("ZODCHI_FAKE_CODEX_NODE").unwrap_or_else(|| "node".into());
    let mut command = Command::new(node);
    command
        .stdin(Stdio::null())
        .args(["-e", CHECK, "--"])
        .arg(file)
        .arg(name);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "fixture Node check adapter failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
        .into());
    }
    Ok(serde_json::from_slice(&output.stdout).map_err(io::Error::other)?)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points can redirect a path as well.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn copy_field(target: &mut Value, field: &str, source: &Value, key: &str) {
    if let Some(value) = source.get(key) {
        target[field] = value.clone();
    }
}

// /^Step: (.+?) \([a-z][a-z0-9-]* v/m
fn repair_fixture_step(prompt: &str) -> Option<&str> {
    let step = prompt.lines().find_map(|line| {
        line.strip_prefix("Step: ")?
            .split_once(". Round: ")
            .map(|(step, _)| step)
    })?;
    let number = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if let Some(round) = step.strip_prefix("rr confirm ") {
        return number(round).then_some(step);
    }
    let (round, cycle) = step.strip_prefix("rr review ")?.split_once('.')?;
    (number(round) && number(cycle)).then_some(step)
}

fn step_name(prompt: &str) -> &str {
    prompt
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .find_map(|line| {
            let rest = line.strip_prefix("Step: ")?;
            // Keep the exact non-greedy capture, including any spaces within it.
            rest.match_indices(" (").find_map(|(index, _)| {
                let suffix = &rest.as_bytes()[index + 2..];
                if index == 0 || !suffix.first()?.is_ascii_lowercase() {
                    return None;
                }
                let end = suffix
                    .iter()
                    .position(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-'))?;
                suffix[end..].starts_with(b" v").then_some(&rest[..index])
            })
        })
        .unwrap_or_default()
}

fn no_answer(step: &str) -> String {
    format!("fake codex: no scripted answer for step \"{step}\"")
}

fn matching_answer(markers: &Value, prompt: &str) -> Option<Value> {
    match markers {
        Value::Object(fields) => ordered_fields(fields)
            .into_iter()
            .find_map(|(key, answer)| prompt.contains(key.as_str()).then(|| answer.clone())),
        Value::Array(answers) => answers.iter().enumerate().find_map(|(index, answer)| {
            prompt.contains(&index.to_string()).then(|| answer.clone())
        }),
        Value::String(answers) => answers
            .encode_utf16()
            .enumerate()
            .find_map(|(index, unit)| {
                prompt
                    .contains(&index.to_string())
                    .then(|| Value::String(String::from_utf16_lossy(&[unit])))
            }),
        _ => None,
    }
}

// Share ordering between Object.keys marker lookup and JSON.stringify.
fn ordered_fields(fields: &serde_json::Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = fields.iter().collect();
    entries.sort_by_key(|(key, _)| {
        key.parse::<u32>()
            .ok()
            .filter(|&index| index != u32::MAX && index.to_string() == key.as_str())
            .unwrap_or(u32::MAX)
    });
    entries
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

// The echoed ID and threadId can contain numbers anywhere inside a JSON value.
fn write_message(out: &mut impl Write, value: &Value) -> io::Result<()> {
    match value {
        Value::Number(number) => out.write_all(js_number(number).as_bytes())?,
        Value::Array(items) => {
            out.write_all(b"[")?;
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                write_message(out, item)?;
            }
            out.write_all(b"]")?;
        }
        Value::Object(fields) => {
            out.write_all(b"{")?;
            for (i, (key, value)) in ordered_fields(fields).into_iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                serde_json::to_writer(&mut *out, key)?;
                out.write_all(b":")?;
                write_message(out, value)?;
            }
            out.write_all(b"}")?;
        }
        _ => serde_json::to_writer(out, value)?,
    }
    Ok(())
}

fn js_number(number: &serde_json::Number) -> String {
    let n = number.as_f64().expect("finite JSON number");
    if n == 0.0 {
        "0".into()
    } else if n.abs() >= 1e21 {
        format!("{n:e}").replace('e', "e+")
    } else if n.abs() < 1e-6 {
        format!("{n:e}")
    } else {
        n.to_string()
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Number(n) => js_number(n),
        _ => value.to_string(),
    }
}

fn timestamp() -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("fixture clock before 1970");
    let secs = elapsed.as_secs();
    // Convert Unix days to the Gregorian calendar by counting 400-year eras from March.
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
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        elapsed.subsec_millis()
    )
}
