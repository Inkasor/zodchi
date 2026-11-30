use super::{observe, record_flow, Observations};
use crate::harness::{real_path, World};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89";

pub fn cli_keyed_job(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "cli-keyed-job";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let repo = setup(w)?;
        keyed_job(w, exe, &repo, observations)
    })
}

pub fn cli_image_job(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "cli-image-job";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let repo = setup(w)?;
        image_job(w, exe, &repo, observations)
    })
}

pub fn cli_dead_worker(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "cli-dead-worker";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        fs::write(w.zhome.join("config.json"), r#"{"maxParallelJobs":2}"#)?;
        let repo = setup(w)?;
        let mut held = Vec::new();
        let mut result = dead_worker(w, exe, &repo, observations, &mut held);
        for key in held.into_iter().rev() {
            result = result.and(w.release(key));
        }
        result
    })
}

fn setup(w: &mut World) -> io::Result<PathBuf> {
    w.out = w.root.join("outputs");
    fs::create_dir_all(&w.out)?;
    let repo = w.repo.clone();
    init_repo(w, &repo, "repo", true)?;
    Ok(repo)
}

fn init_repo(w: &mut World, repo: &Path, name: &str, ignore: bool) -> io::Result<()> {
    fs::create_dir_all(repo)?;
    let cwd = w.root.clone();
    let (code, _, _) = w.command(
        Path::new("git"),
        &[
            "-c",
            "init.defaultBranch=main",
            "init",
            "-q",
            &repo.to_string_lossy(),
        ]
        .map(String::from),
        &cwd,
    )?;
    w.assertion(format!("git init {name}"), code == 0)?;
    if ignore {
        fs::write(repo.join(".gitignore"), b".agent-tmp/\n")?;
    }
    Ok(())
}

struct Reply {
    code: i32,
    body: Value,
    stderr: String,
}

impl Reply {
    fn from_output((code, stdout, stderr): (i32, String, String)) -> Self {
        Self {
            code,
            body: serde_json::from_str(&stdout).unwrap_or(Value::Null),
            stderr,
        }
    }

    fn job(&self) -> &Value {
        &self.body["job"]
    }

    fn has_status(&self, code: i32, status: &str) -> bool {
        self.code == code && self.job()["status"] == status
    }

    fn refused(&self, message: &str) -> bool {
        self.code == 1 && self.stderr.contains(message)
    }
}

fn cli(w: &mut World, exe: &Path, cwd: &Path, args: &[&str]) -> io::Result<Reply> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    w.command(exe, &args, cwd).map(Reply::from_output)
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

fn turns(w: &World, needle: &str) -> io::Result<Vec<Value>> {
    let text = match fs::read_to_string(w.codex.join("fake-turns.jsonl")) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let entries = text
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    Ok(entries
        .into_iter()
        .filter(|entry| entry["prompt"].as_str().is_some_and(|p| p.contains(needle)))
        .collect())
}

fn same_path(path: &str, expected: &Path) -> io::Result<bool> {
    let actual = match real_path(Path::new(path)) {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let expected = real_path(expected)?;
    if cfg!(windows) {
        return Ok(
            actual.to_string_lossy().to_lowercase() == expected.to_string_lossy().to_lowercase()
        );
    }
    Ok(actual == expected)
}

fn keyed_job(w: &mut World, exe: &Path, repo: &Path, obs: &mut Observations) -> io::Result<()> {
    let p1 = w.prompt("p1.md", "hello one\n")?;
    let p1 = p1.to_string_lossy();
    let submit = ["submit", "--role", "ask", "--key", "k1", "--prompt", &p1];
    let submitted = cli(w, exe, repo, &submit)?;
    check(
        w,
        "submit stores the job and returns at once",
        submitted.code == 0 && submitted.body["created"] == true,
    )?;
    check(
        w,
        "the new job is queued or running",
        matches!(
            submitted.job()["status"].as_str(),
            Some("queued" | "running")
        ),
    )?;
    let created_at = submitted.job().get("createdAt");

    let answer_path = w.dir.join("out/k1.txt");
    let waited = cli(
        w,
        exe,
        repo,
        &[
            "wait",
            "--key",
            "k1",
            "--wait-sec",
            "60",
            "--out",
            &answer_path.to_string_lossy(),
        ],
    )?;
    check(
        w,
        "wait ends with the final status (the worker outlived the submit)",
        waited.has_status(0, "succeeded"),
    )?;
    let answer = fs::read(&answer_path)?;
    observe(w, obs, "keyedAnswerBytes", json!(answer));
    let text = String::from_utf8_lossy(&answer);
    let correct_home = match text.strip_prefix("CODEX_HOME=") {
        Some(path) => same_path(path.trim(), &w.codex)?,
        None => false,
    };
    check(
        w,
        "--out holds the answer, made in the Codex home of the account",
        correct_home,
    )?;
    check(
        w,
        "the job names the account it ran on",
        waited.job()["account"] == "default",
    )?;
    let looked = cli(w, exe, repo, &["job", "--key", "k1"])?;
    check(
        w,
        "job prints the same job",
        looked.has_status(0, "succeeded") && looked.job().get("createdAt") == created_at,
    )?;

    let again = cli(w, exe, repo, &submit)?;
    check(
        w,
        "the same request from a fresh client returns the same job",
        again.has_status(0, "succeeded")
            && again.body["created"] == false
            && again.job().get("createdAt") == created_at,
    )?;
    let rerun = cli(
        w,
        exe,
        repo,
        &[
            "run",
            "--role",
            "ask",
            "--key",
            "k1",
            "--prompt",
            &p1,
            "--wait-sec",
            "60",
        ],
    )?;
    check(
        w,
        "run with the same request is that job too",
        rerun.code == 0 && rerun.body["created"] == false,
    )?;
    let first_turns = turns(w, "hello one")?;
    observe(w, obs, "turnsAfterRepeat", json!(first_turns));
    check(w, "the fake ran the request once", first_turns.len() == 1)?;

    let p2 = w.prompt("p2.md", "hello two\n")?;
    let p2 = p2.to_string_lossy();
    let changed = cli(
        w,
        exe,
        repo,
        &["submit", "--role", "ask", "--key", "k1", "--prompt", &p2],
    )?;
    let collision = "already belongs to a different request";
    check(
        w,
        "another request on the key is refused",
        changed.refused(collision),
    )?;
    let effort = cli(
        w,
        exe,
        repo,
        &[
            "submit", "--role", "ask", "--key", "k1", "--prompt", &p1, "--effort", "high",
        ],
    )?;
    check(
        w,
        "the same prompt with another effort is another request",
        effort.refused(collision),
    )?;
    let changed_turns = turns(w, "hello two")?;
    let original_turns = turns(w, "hello one")?;
    observe(
        w,
        obs,
        "turnsAfterRefusals",
        json!({"changed": changed_turns, "original": original_turns}),
    );
    check(
        w,
        "the refusals ran nothing",
        changed_turns.is_empty() && original_turns.len() == 1,
    )?;

    let structured_path = w.dir.join("out/j1.json");
    let structured = cli(
        w,
        exe,
        repo,
        &[
            "run",
            "--role",
            "structured",
            "--key",
            "j1",
            "--prompt",
            &p1,
            "--wait-sec",
            "60",
            "--out",
            &structured_path.to_string_lossy(),
        ],
    )?;
    check(w, "a role with a schema succeeds", structured.code == 0)?;
    let bytes = fs::read(structured_path)?;
    observe(w, obs, "structuredAnswerBytes", json!(bytes));
    let answer: Value = serde_json::from_slice(&bytes)?;
    let correct_home = match answer["codexHome"].as_str() {
        Some(path) => same_path(path, &w.codex)?,
        None => false,
    };
    check(w, "--out holds the JSON of the schema", correct_home)?;
    let attachment = w.prompt("notes.txt", "attached words\n")?;
    let attached = cli(
        w,
        exe,
        repo,
        &[
            "run",
            "--role",
            "ask",
            "--key",
            "a1",
            "--prompt",
            &p2,
            "--attach",
            &attachment.to_string_lossy(),
            "--wait-sec",
            "60",
        ],
    )?;
    check(w, "a call with an attachment succeeds", attached.code == 0)?;
    let sent = turns(w, "attached words")?;
    observe(w, obs, "attachmentTurns", json!(sent));
    check(
        w,
        "the attachment reached the model inside the prompt",
        sent.len() == 1
            && sent[0]["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("<attachment path=")),
    )?;

    let fail = w.prompt("fail.md", "FAIL now\n")?;
    let failed = cli(
        w,
        exe,
        repo,
        &[
            "run",
            "--role",
            "ask",
            "--key",
            "f1",
            "--prompt",
            &fail.to_string_lossy(),
            "--wait-sec",
            "60",
        ],
    )?;
    check(
        w,
        "a failed turn ends failed, exit 2",
        failed.has_status(2, "failed"),
    )?;
    let bad_key = cli(
        w,
        exe,
        repo,
        &[
            "submit", "--role", "ask", "--key", "bad key!", "--prompt", &p1,
        ],
    )?;
    check(
        w,
        "a key outside A-Z a-z 0-9 . _ - is refused",
        bad_key.refused("--key is 1-96 characters"),
    )?;

    let unignored = w.dir.join("unignored");
    init_repo(w, &unignored, "unignored", false)?;
    let refused = cli(
        w,
        exe,
        &unignored,
        &["submit", "--role", "ask", "--key", "u1", "--prompt", &p1],
    )?;
    check(
        w,
        "a repository that does not ignore .agent-tmp/ is refused",
        refused.refused("does not ignore .agent-tmp/"),
    )?;
    let stored = unignored.join(".agent-tmp").try_exists()?;
    observe(w, obs, "unignoredAgentTmpExists", json!(stored));
    check(w, "nothing was stored there", !stored)?;

    let outside = w.dir.join("not-a-repo");
    fs::create_dir_all(&outside)?;
    let nowhere = cli(
        w,
        exe,
        &outside,
        &["submit", "--role", "ask", "--key", "n1", "--prompt", &p1],
    )?;
    check(
        w,
        "outside a repository the call is refused",
        nowhere.refused("inside a Git repository"),
    )?;
    let rooted = cli(
        w,
        exe,
        &outside,
        &[
            "run",
            "--role",
            "ask",
            "--key",
            "n1",
            "--prompt",
            &p1,
            "--root",
            &repo.to_string_lossy(),
            "--wait-sec",
            "60",
        ],
    )?;
    check(
        w,
        "--root names the repository from outside it",
        rooted.code == 0,
    )?;
    let stored = repo.join(".agent-tmp/gateway/n1/job.json").try_exists()?;
    observe(w, obs, "rootedJobExists", json!(stored));
    check(
        w,
        "the job lives in .agent-tmp/gateway/<key>/ of that repository",
        stored,
    )
}

fn image_job(w: &mut World, exe: &Path, repo: &Path, obs: &mut Observations) -> io::Result<()> {
    let input = w.dir.join("in.png");
    fs::write(&input, PNG)?;
    let output = w.dir.join("out/picture.png");
    let prompt = w.prompt("dot.md", "draw a dot\n")?;
    let result = cli(
        w,
        exe,
        repo,
        &[
            "run",
            "--role",
            "picture",
            "--key",
            "img1",
            "--prompt",
            &prompt.to_string_lossy(),
            "--image",
            &input.to_string_lossy(),
            "--wait-sec",
            "60",
            "--out",
            &output.to_string_lossy(),
        ],
    )?;
    check(
        w,
        "the image job succeeds",
        result.has_status(0, "succeeded") && result.job()["kind"] == "image",
    )?;
    let bytes = fs::read(output)?;
    observe(w, obs, "outputImageBytes", json!(bytes));
    check(
        w,
        "--out is the PNG the model made",
        bytes.starts_with(&PNG[..8]),
    )?;
    check(
        w,
        "one file written",
        result.body["written"]
            .as_array()
            .is_some_and(|files| files.len() == 1),
    )?;
    let bytes = fs::read(repo.join(".agent-tmp/gateway/img1/in-0.png"))?;
    observe(w, obs, "storedInputImageBytes", json!(bytes));
    check(w, "the input image is stored with the job", bytes == PNG)?;
    let sent = turns(w, "draw a dot")?;
    observe(w, obs, "imageTurns", json!(sent));
    check(
        w,
        "the turn ran as an image job",
        sent.first().is_some_and(|turn| turn["image"] == true),
    )?;

    let not_image = w.dir.join("not-an-image.png");
    fs::write(&not_image, b"plain text")?;
    let bad = cli(
        w,
        exe,
        repo,
        &[
            "submit",
            "--role",
            "picture",
            "--key",
            "img2",
            "--prompt",
            &prompt.to_string_lossy(),
            "--image",
            &not_image.to_string_lossy(),
        ],
    )?;
    check(
        w,
        "an input that is not an image is refused",
        bad.refused("PNG, JPEG or WebP"),
    )?;
    let occupied = repo.join(".agent-tmp/gateway/img2").try_exists()?;
    observe(w, obs, "refusedImageKeyExists", json!(occupied));
    check(w, "the refused key stays free", !occupied)
}

fn until<T>(
    name: &str,
    timeout: Duration,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {name}"),
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn hold(w: &World, held: &mut Vec<&'static str>, key: &'static str) -> io::Result<PathBuf> {
    held.push(key);
    w.prompt(&format!("{key}.md"), &format!("HOLD:{key}\n"))
}

fn worker_pid(job: &Value) -> Option<u32> {
    u32::try_from(job["workerPid"].as_u64()?)
        .ok()
        .filter(|pid| *pid > 0)
}

fn dead_worker(
    w: &mut World,
    exe: &Path,
    repo: &Path,
    obs: &mut Observations,
    held: &mut Vec<&'static str>,
) -> io::Result<()> {
    let prompt = hold(w, held, "dead")?;
    let sub = cli(
        w,
        exe,
        repo,
        &[
            "submit",
            "--role",
            "ask",
            "--key",
            "dead1",
            "--prompt",
            &prompt.to_string_lossy(),
        ],
    )?;
    check(w, "submitted", sub.code == 0)?;
    let marker = w.codex.join("fake-entered-dead");
    until("the turn entered the fake", Duration::from_secs(30), || {
        Ok(marker.try_exists()?.then_some(()))
    })?;
    observe(w, obs, "deadTurnEntered", json!(marker.try_exists()?));
    let running = cli(w, exe, repo, &["job", "--key", "dead1"])?;
    check(w, "the job is running", running.has_status(3, "running"))?;

    let codex_pid = fs::read_to_string(marker)?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid > 0);
    let codex_alive = codex_pid.map(process::alive).transpose()?.unwrap_or(false);
    observe(
        w,
        obs,
        "runningCodex",
        json!({"pid": codex_pid, "alive": codex_alive}),
    );
    check(w, "the Codex process of the turn is alive", codex_alive)?;
    let worker = worker_pid(running.job());
    let worker_alive = worker.map(process::alive).transpose()?.unwrap_or(false);
    observe(
        w,
        obs,
        "runningWorker",
        json!({"pid": worker, "alive": worker_alive}),
    );
    check(w, "the worker is alive", worker_alive)?;
    let codex_pid = codex_pid.expect("live Codex PID was checked");
    let worker = worker.expect("live worker PID was checked");
    process::kill(worker)?;
    until("the worker is gone", Duration::from_secs(10), || {
        Ok((!process::alive(worker)?).then_some(()))
    })?;
    observe(w, obs, "runningWorkerExited", json!(worker));

    // Launch all four readers before joining any of them, and retain their request order.
    let args = ["job", "--key", "dead1"].map(String::from);
    let mut pending = Vec::new();
    let started = (0..4).try_for_each(|_| {
        pending.push(w.start_command(exe, &args, repo)?);
        Ok::<(), io::Error>(())
    });
    let results = pending
        .into_iter()
        .map(|command| command.finish(w))
        .collect::<Vec<_>>();
    started?;
    let readers = results
        .into_iter()
        .map(|result| result.map(Reply::from_output))
        .collect::<io::Result<Vec<_>>>()?;
    for reader in &readers {
        check(
            w,
            "a fresh look-up reports unknown, exit 2",
            reader.has_status(2, "unknown"),
        )?;
    }
    let first = readers[0].job();
    let finished_at = first.get("finishedAt");
    check(
        w,
        "every reader got the same end",
        readers
            .iter()
            .all(|reader| reader.job().get("finishedAt") == finished_at),
    )?;
    check(
        w,
        "the error says the turn may have run",
        first["error"]
            .as_str()
            .is_some_and(|error| error.contains("whether the turn ran is unknown")),
    )?;
    let codex_alive = process::alive(codex_pid)?;
    observe(
        w,
        obs,
        "codexAfterReconciliation",
        json!({"pid": codex_pid, "alive": codex_alive}),
    );
    check(
        w,
        "the Codex process of the dead worker was stopped",
        !codex_alive,
    )?;

    let later = cli(w, exe, repo, &["wait", "--key", "dead1", "--wait-sec", "5"])?;
    check(
        w,
        "the end stands",
        later.has_status(2, "unknown") && later.job().get("finishedAt") == finished_at,
    )?;
    let ran = turns(w, "HOLD:dead")?;
    observe(w, obs, "deadWorkerTurns", json!(ran));
    check(w, "the turn was never run again", ran.len() == 1)?;

    let fillers = ["fill1", "fill2"];
    for key in fillers {
        let prompt = hold(w, held, key)?;
        let fill = cli(
            w,
            exe,
            repo,
            &[
                "submit",
                "--role",
                "ask",
                "--key",
                key,
                "--prompt",
                &prompt.to_string_lossy(),
            ],
        )?;
        w.assertion(format!("{key} takes a place"), fill.code == 0)?;
    }
    let markers = fillers.map(|key| w.codex.join(format!("fake-entered-{key}")));
    until("both places are taken", Duration::from_secs(30), || {
        Ok((markers[0].try_exists()? && markers[1].try_exists()?).then_some(()))
    })?;
    let filler_pids = markers.map(fs::read_to_string);
    let [first_filler, second_filler] = filler_pids;
    observe(
        w,
        obs,
        "occupiedPlaces",
        json!({"fill1": first_filler?, "fill2": second_filler?}),
    );

    let prompt = w.prompt("queued.md", "waiting in the queue\n")?;
    let queued = cli(
        w,
        exe,
        repo,
        &[
            "submit",
            "--role",
            "ask",
            "--key",
            "queued1",
            "--prompt",
            &prompt.to_string_lossy(),
        ],
    )?;
    check(w, "a third job is submitted", queued.code == 0)?;
    let queued_worker = until(
        "its worker waits for a place",
        Duration::from_secs(30),
        || {
            let read = cli(w, exe, repo, &["job", "--key", "queued1"])?;
            Ok(worker_pid(read.job()).filter(|_| read.job()["status"] == "queued"))
        },
    )?;
    observe(w, obs, "queuedWorker", json!(queued_worker));
    process::kill(queued_worker)?;
    until("the queued worker is gone", Duration::from_secs(10), || {
        Ok((!process::alive(queued_worker)?).then_some(()))
    })?;
    observe(w, obs, "queuedWorkerExited", json!(queued_worker));
    let settled = cli(w, exe, repo, &["job", "--key", "queued1"])?;
    check(
        w,
        "a worker dead before the model call: failed",
        settled.has_status(2, "failed"),
    )?;
    check(
        w,
        "the error says nothing was spent",
        settled.job()["error"].as_str().is_some_and(|error| {
            error.contains("before the model call; the model was not asked and nothing was spent")
        }),
    )?;
    for key in fillers {
        w.release(key)?;
    }
    let ran = turns(w, "waiting in the queue")?;
    observe(w, obs, "queuedWorkerTurns", json!(ran));
    check(w, "the model was never asked", ran.is_empty())
}

#[cfg(unix)]
mod process {
    use std::io;

    unsafe extern "C" {
        #[link_name = "kill"]
        fn kill_pid(pid: i32, signal: i32) -> i32;
    }

    fn signal(pid: u32, signal: i32) -> io::Result<()> {
        let pid = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 0)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid process ID"))?;
        // Positive PIDs address one process, leaving its descendants to the gateway.
        if unsafe { kill_pid(pid, signal) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn alive(pid: u32) -> io::Result<bool> {
        match signal(pid, 0) {
            Ok(()) => Ok(true),
            Err(e) if e.raw_os_error() == Some(1) => Ok(true), // EPERM
            Err(e) if e.raw_os_error() == Some(3) => Ok(false), // ESRCH
            Err(e) => Err(e),
        }
    }

    pub fn kill(pid: u32) -> io::Result<()> {
        signal(pid, 9) // SIGKILL
    }
}

#[cfg(windows)]
mod process {
    use std::{
        ffi::c_void,
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(process: *mut c_void, millis: u32) -> u32;
        fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
    }

    fn open(pid: u32, access: u32) -> io::Result<OwnedHandle> {
        if pid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid process ID",
            ));
        }
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    pub fn alive(pid: u32) -> io::Result<bool> {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_TIMEOUT: u32 = 258;
        let process = match open(pid, SYNCHRONIZE) {
            Ok(process) => process,
            Err(e) if e.raw_os_error() == Some(5) => return Ok(true), // ERROR_ACCESS_DENIED
            Err(e) if e.raw_os_error() == Some(87) => return Ok(false), // ERROR_INVALID_PARAMETER
            Err(e) => return Err(e),
        };
        match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(false),
            WAIT_TIMEOUT => Ok(true),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub fn kill(pid: u32) -> io::Result<()> {
        const PROCESS_TERMINATE: u32 = 1;
        let process = open(pid, PROCESS_TERMINATE)?;
        // Signal only the worker, as Node's SIGKILL does on Windows.
        if unsafe { TerminateProcess(process.as_raw_handle(), 1) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}
