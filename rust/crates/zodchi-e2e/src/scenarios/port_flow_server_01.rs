use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::{selected_codex_fixture, World},
};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(25);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_server_approve(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-server-approve";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let s = ServerFlow::create(w, bin, false)?;
        s.with_server(w, |w, address| approve(w, exe, observations, &s, address))
    })
}

pub fn flow_server_resume_before_post(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-server-resume-before-post";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let s = ServerFlow::create(w, bin, true)?;
        s.with_server(w, |w, _| resume_before_post(w, exe, observations, &s))
    })
}

fn approve(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    s: &ServerFlow,
    address: SocketAddr,
) -> io::Result<()> {
    let proxy = RequestProxy::start(address)?;
    let origin = format!("http://{}", proxy.address);
    s.configure_flow(w, &origin)?;
    s.script_answers()?;
    let args = s.args(w)?;
    let first = s.flow(
        w,
        exe,
        "--args",
        &args,
        &[("ZODCHI_FLOW_CUT", "submit write")],
    )?;
    w.assertion(
        "cut right after the write job was posted".into(),
        first.code == 75,
    )?;
    let id = run_id(w)?;
    let write_key = format!("flow-{id}-write");
    let review_key = format!("flow-{id}-review-1");
    equal(
        w,
        observations,
        "jobsAfterCut",
        json!(s.user.jobs(true)?),
        json!([write_key]),
        "the server took the write job",
    )?;
    equal(
        w,
        observations,
        "claimAfterCut",
        claim_status(s)?,
        json!("open"),
        "the claim stays open across the cut",
    )?;

    let events = run_events(w, &id)?;
    let intent = events
        .iter()
        .find(|e| e["kind"] == "intent" && e["step"] == "write")
        .ok_or_else(|| io::Error::other("missing journaled write intent"))?;
    let request_file = run_dir(w, &id).join(required_str(intent, "request")?);
    let frozen = fs::read(&request_file)?;
    let request: Value = serde_json::from_slice(&frozen)?;
    let key = required_str(intent, "key")?;
    equal(
        w,
        observations,
        "writeIntentBinding",
        json!([request["role"]["server"], request["role"]["user"], key]),
        json!([origin, s.user.id, write_key]),
        "the request pins the server, authenticated account and write key",
    )?;

    let route = format!("/v1/jobs/{key}");
    let result_route = format!("{route}/result");
    let (before_status, before) = lookup(address, &s.user.token, &route)?;
    let before_job = &before["job"];
    equal(
        w,
        observations,
        "lookupBeforeResume",
        json!([before_status, before_job["key"]]),
        json!([200, key]),
        "the journaled key resolves before resume",
    )?;
    observe(
        w,
        observations,
        "createdAtBeforeResume",
        before_job["createdAt"].clone(),
    );
    w.assertion(
        "the lookup identifies a stored job".into(),
        before_job["createdAt"].is_string(),
    )?;

    let started = wait_for_writer(address, &route, &s.user)?;
    observe(
        w,
        observations,
        "writerIdentityBeforeResume",
        json!([started["workerPid"], started["turnStartedAt"]]),
    );
    equal(
        w,
        observations,
        "serverStepsBeforeResume",
        json!(s.user.steps()?),
        json!(["write"]),
        "only the writer started before resume",
    )?;
    let requests_before = proxy.requests();
    equal(
        w,
        observations,
        "postStatusesBeforeResume",
        json!(posts(&requests_before)),
        json!([201]),
        "one successful submission before the cut",
    )?;

    let res = s.flow(w, exe, "--resume", &id, &[])?;
    let requests_after = proxy.requests();
    let reentry = &requests_after[requests_before.len()..];
    observe(
        w,
        observations,
        "requestsOnResume",
        json!(reentry.iter().map(Request::value).collect::<Vec<_>>()),
    );
    w.assertion(
        "the client looks up the journaled write key on resume".into(),
        reentry
            .iter()
            .any(|entry| entry.matches("GET", &route, 200)),
    )?;
    w.assertion(
        "the client fetches the result under the same key".into(),
        reentry
            .iter()
            .any(|entry| entry.matches("GET", &result_route, 200)),
    )?;

    let (after_status, after) = lookup(address, &s.user.token, &route)?;
    let after_job = &after["job"];
    equal(
        w,
        observations,
        "lookupAfterResume",
        json!([
            after_status,
            after_job["key"],
            after_job["createdAt"],
            after_job["status"]
        ]),
        json!([200, key, before_job["createdAt"], "succeeded"]),
        "the same remote job succeeded",
    )?;
    equal(
        w,
        observations,
        "writerIdentityAfterResume",
        json!([after_job["workerPid"], after_job["turnStartedAt"]]),
        json!([started["workerPid"], started["turnStartedAt"]]),
        "the reattached job keeps its worker and turn identity",
    )?;
    equal(
        w,
        observations,
        "requestBytesPreserved",
        json!(fs::read(&request_file)? == frozen),
        json!(true),
        "resume keeps the journaled request bytes",
    )?;

    let (answer_status, answer) = lookup(address, &s.user.token, &result_route)?;
    equal(
        w,
        observations,
        "remoteResultStatus",
        json!(answer_status),
        json!(200),
        "the remote result is available by the same key",
    )?;
    observe(w, observations, "remoteResult", answer.clone());
    let receipts = run_events(w, &id)?
        .into_iter()
        .filter(|e| e["kind"] == "done" && e["step"] == "write")
        .map(|e| e["result"].clone())
        .collect::<Vec<_>>();
    equal(
        w,
        observations,
        "writeReceipts",
        json!(receipts),
        json!([answer]),
        "one persisted write receipt contains the remote answer",
    )?;
    w.assertion(
        "the resumed run ends approved, exit 0".into(),
        res.code == 0
            && res.value["verdict"] == "approved"
            && res.value["approved"] == true
            && res.value["runId"] == id,
    )?;
    equal(
        w,
        observations,
        "postStatusesAfterResume",
        json!(posts(&requests_after)),
        json!([201, 201]),
        "two actual POSTs in total, one writer and one reviewer",
    )?;
    equal(
        w,
        observations,
        "serverStepsAfterResume",
        json!(s.user.steps()?),
        json!(["write", "review 1"]),
        "the writer and the reviewer each ran once, on the server",
    )?;
    let local_turns = turns(&w.codex)?.len();
    equal(
        w,
        observations,
        "localTurnsAfterResume",
        json!(local_turns),
        json!(0),
        "no model turn ran on this machine",
    )?;
    equal(
        w,
        observations,
        "jobsAfterResume",
        json!(s.user.jobs(true)?),
        json!([review_key, write_key]),
        "the server holds one job per step, under the journaled keys",
    )?;

    let write = s.user.request(&write_key)?;
    let review = s.user.request(&review_key)?;
    let write_role = &write["role"];
    let review_role = &review["role"];
    equal(
        w,
        observations,
        "writeRole",
        json!([
            write_role["name"],
            write_role["model"],
            write_role["effort"]
        ]),
        json!(["flow-patch", "fake-writer", "medium"]),
        "the write job",
    )?;
    let patch_schema = schema(w, "v2/patch.schema.json")?;
    equal(
        w,
        observations,
        "writeSchema",
        write_role["outputSchema"].clone(),
        patch_schema,
        "the write job answers by the pinned exact-edit schema sent with the request",
    )?;
    equal(
        w,
        observations,
        "reviewRole",
        json!([review_role["name"], review_role["model"]]),
        json!(["code-review", "fake-reviewer"]),
        "the review job",
    )?;
    let mut review_schema = schema(w, "v1/review.schema.json")?;
    review_schema["properties"]["gaps"]["items"]["required"]
        .as_array_mut()
        .ok_or_else(|| io::Error::other("missing gap schema requirements"))?
        .push(json!("candidateFiles"));
    equal(
        w,
        observations,
        "reviewSchema",
        review_role["outputSchema"].clone(),
        review_schema,
        "the review job answers by the flow's review schema, not the installed role's",
    )?;
    let review_turn = s
        .user
        .turn("review 1")?
        .ok_or_else(|| io::Error::other("missing server review turn"))?;
    let prompt = required_str(&review_turn, "prompt")?;
    equal(
        w,
        observations,
        "reviewPromptAttachments",
        json!([
            prompt.contains("REVIEW-BASE-MARKER"),
            prompt.contains("<attachment path=\"change.diff\">")
        ]),
        json!([true, true]),
        "the review prompt carries the base REVIEW.md and the diff, inlined",
    )?;
    equal(
        w,
        observations,
        "commitCount",
        json!(s.flow.commits()?.len()),
        json!(1),
        "one commit, made locally",
    )?;
    let message = s.git(w, &["log", "-1", "--format=%B"])?;
    equal(
        w,
        observations,
        "commitVerificationStamp",
        json!(message.contains("Verified: checks exit 0; args.verify exit 0")),
        json!(true),
        "the commit carries the stamp of the local checks",
    )?;

    let events = run_events(w, &id)?;
    let executors = events
        .iter()
        .filter(|e| e["kind"] == "intent" && e["effect"] == "gateway job")
        .map(|e| json!([e["step"], e["executor"]]))
        .collect::<Vec<_>>();
    equal(
        w,
        observations,
        "modelIntentExecutors",
        json!(executors),
        json!([["write", "server"], ["review 1", "server"]]),
        "each model step's intent names the server executor",
    )?;
    equal(
        w,
        observations,
        "writeIntentsAfterResume",
        json!(write_events(&events, "intent")),
        json!(1),
        "one intent for the write step",
    )?;
    equal(
        w,
        observations,
        "writeSubmissionsAfterResume",
        json!(write_events(&events, "submitted")),
        json!(0),
        "the resumed run did not submit the write step again",
    )?;
    equal(
        w,
        observations,
        "claimAfterResume",
        claim_status(s)?,
        json!("done"),
        "the claim is closed as done",
    )?;
    s.no_token(w, observations, &id, &[&res, &first])?;
    proxy.finish()
}

fn resume_before_post(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    s: &ServerFlow,
) -> io::Result<()> {
    let other = s
        .other
        .as_ref()
        .ok_or_else(|| io::Error::other("missing second server user"))?;
    s.script_answers()?;
    equal(
        w,
        observations,
        "jobsBeforeRefusal",
        json!(s.user.jobs(true)?),
        json!([]),
        "the user has no job yet",
    )?;
    let jobs = &s.user.jobs_dir;
    match fs::remove_dir_all(jobs) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    fs::create_dir_all(s.user.home.parent().unwrap())?;
    fs::write(jobs, "not a folder")?;
    let args = s.args(w)?;
    let first = s.flow(w, exe, "--args", &args, &[])?;
    w.assertion(
        "the POST of the write step was refused".into(),
        first.code == 2 && first.value["stoppedAt"] == "infrastructure at write",
    )?;

    let id = run_id(w)?;
    let events = run_events(w, &id)?;
    let submissions = events.iter().filter(|e| e["kind"] == "submitted").count();
    equal(
        w,
        observations,
        "writeIntentAndSubmissionsAfterRefusal",
        json!([write_events(&events, "intent"), submissions]),
        json!([1, 0]),
        "the write step has its intent and no submitted record",
    )?;
    fs::remove_file(jobs)?;

    s.write_token(other)?;
    let foreign = s.flow(w, exe, "--resume", &id, &[])?;
    w.assertion(
        "with another account's token the resume is an infrastructure stop".into(),
        foreign.code == 2 && foreign.value["stoppedAt"] == "infrastructure at write",
    )?;
    let why = foreign.value["infra"].as_str().unwrap_or_default();
    equal(
        w,
        observations,
        "foreignResumeAccountDiagnostic",
        json!([
            why.contains(&format!("made for the account {}", s.user.id)),
            why.contains(&format!("is of the account {}", other.id)),
        ]),
        json!([true, true]),
        "it names the request's account and the token's",
    )?;
    equal(
        w,
        observations,
        "otherAccountJobsAndTurns",
        json!([other.jobs(false)?, turns(&other.home)?.len()]),
        json!([[], 0]),
        "no job and no model turn under the other account",
    )?;

    s.write_token(&s.user)?;
    let res = s.flow(w, exe, "--resume", &id, &[])?;
    w.assertion(
        "the resumed run ends approved".into(),
        res.code == 0 && res.value["verdict"] == "approved" && res.value["runId"] == id,
    )?;
    let write_key = format!("flow-{id}-write");
    equal(w, observations, "repostDiagnostic",
        json!(res.err.contains(&format!("did not know {write_key}; its journaled request was posted again under the same key (a new job)"))),
        json!(true), "the journaled request of the write step was posted again under its own key")?;
    equal(
        w,
        observations,
        "serverStepsAfterResume",
        json!(s.user.steps()?),
        json!(["write", "review 1"]),
        "each model turn ran once",
    )?;
    equal(
        w,
        observations,
        "jobsAfterResume",
        json!(s.user.jobs(true)?),
        json!([format!("flow-{id}-review-1"), write_key]),
        "one job per step, under the journaled keys",
    )?;
    let intents = write_events(&run_events(w, &id)?, "intent");
    equal(
        w,
        observations,
        "writeIntentsAfterResume",
        json!(intents),
        json!(1),
        "still one intent for the write step",
    )?;
    equal(
        w,
        observations,
        "commitCount",
        json!(s.flow.commits()?.len()),
        json!(1),
        "one commit",
    )?;
    s.no_token(w, observations, &id, &[&res])
}

fn equal(
    w: &mut World,
    observations: &mut Observations,
    name: &str,
    actual: Value,
    expected: Value,
    message: &str,
) -> io::Result<()> {
    let passed = actual == expected;
    observe(w, observations, name, actual);
    w.assertion(message.into(), passed)
}

fn run_id(w: &World) -> io::Result<String> {
    names(&w.zhome.join("flows"), false)?
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::other("missing flow run"))
}

fn run_dir(w: &World, id: &str) -> PathBuf {
    w.zhome.join("flows").join(id)
}

fn run_events(w: &World, id: &str) -> io::Result<Vec<Value>> {
    FlowWorld::journal(&run_dir(w, id).join("events.jsonl"))
}

fn write_events(events: &[Value], kind: &str) -> usize {
    events
        .iter()
        .filter(|e| e["kind"] == kind && e["step"] == "write")
        .count()
}

fn schema(w: &World, name: &str) -> io::Result<Value> {
    let file = w
        .checkout()?
        .join("rust/crates/zodchi-flow-code-package/flows/code-package")
        .join(name);
    read_json(&file)
}

fn claim_status(s: &ServerFlow) -> io::Result<Value> {
    Ok(s.flow.claim()?.unwrap_or(Value::Null)["status"].clone())
}

fn names(dir: &Path, omit_hidden: bool) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error),
    };
    let mut result = Vec::new();
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !omit_hidden || !name.starts_with('.') {
            result.push(name);
        }
    }
    result.sort();
    Ok(result)
}

fn turns(home: &Path) -> io::Result<Vec<Value>> {
    FlowWorld::journal(&home.join("fake-turns.jsonl"))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn required_str<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing string field {key}")))
}

struct FlowResult {
    code: i32,
    out: String,
    err: String,
    value: Value,
}

struct User {
    id: String,
    token: String,
    home: PathBuf,
    jobs_dir: PathBuf,
}

impl User {
    fn add(
        w: &mut World,
        program: &Path,
        data: &Path,
        cwd: &Path,
        temp: &str,
        name: &str,
    ) -> io::Result<Self> {
        let argv = vec![
            "user".into(),
            "add".into(),
            name.into(),
            "--data".into(),
            data.to_string_lossy().into_owned(),
        ];
        // The admin CLI returns the generated fixture token. Keep its capture in the
        // disposable world and redact it from the shared raw command record.
        let capture = w.dir.join("server-admin");
        fs::create_dir_all(&capture)?;
        let index = w.commands.len();
        let out_dir = std::mem::replace(&mut w.out, capture.clone());
        let result = w.command_with_env(program, &argv, cwd, &temp_env(temp));
        w.out = out_dir;
        for (field, bytes_field) in [("stdout", "stdoutBytes"), ("stderr", "stderrBytes")] {
            let entry = &mut w.commands[index];
            if let Some(text) = entry[field].as_str() {
                let redacted = redact_tokens(text);
                if redacted != text {
                    entry[bytes_field] = json!(redacted.as_bytes());
                    entry[field] = json!(redacted);
                }
            }
        }
        for field in ["stdout", "stderr"] {
            let file = capture.join(format!("{index}.{field}"));
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let (code, stdout, _) = result?;
        let answer = serde_json::from_str::<Value>(&stdout).unwrap_or(Value::Null);
        w.assertion(
            "zodchi-server user add succeeds".into(),
            code == 0 && !answer.is_null(),
        )?;
        let id = required_str(&answer, "id")?.to_owned();
        let token = required_str(&answer, "token")?.to_owned();
        let dir = data.join("users").join(&id);
        let home = dir.join("codex-home");
        fs::write(home.join("fake-auth.json"), "{}")?;
        Ok(Self {
            id,
            token,
            home,
            jobs_dir: dir.join("jobs"),
        })
    }

    fn jobs(&self, omit_hidden: bool) -> io::Result<Vec<String>> {
        names(&self.jobs_dir, omit_hidden)
    }

    fn request(&self, key: &str) -> io::Result<Value> {
        read_json(&self.jobs_dir.join(key).join("request.json"))
    }

    fn steps(&self) -> io::Result<Vec<String>> {
        turns(&self.home)?
            .iter()
            .map(|turn| required_str(turn, "step").map(str::to_owned))
            .collect()
    }

    fn turn(&self, step: &str) -> io::Result<Option<Value>> {
        Ok(turns(&self.home)?
            .into_iter()
            .find(|turn| turn["step"] == step))
    }
}

fn redact_tokens(text: &str) -> String {
    let mut remaining = text;
    let mut redacted = String::new();
    while let Some((before, after)) = remaining.split_once("zs_") {
        let token_len = after
            .bytes()
            .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(*ch, b'-' | b'_'))
            .count();
        redacted.push_str(before);
        redacted.push_str("zs_");
        if token_len != 0 {
            redacted.push_str("<redacted>");
        }
        remaining = &after[token_len..];
    }
    redacted.push_str(remaining);
    redacted
}

fn temp_env(temp: &str) -> [(&str, &str); 3] {
    [("TMPDIR", temp), ("TMP", temp), ("TEMP", temp)]
}

struct ServerFlow {
    flow: FlowWorld,
    program: PathBuf,
    cwd: PathBuf,
    data: PathBuf,
    temp: String,
    token_file: PathBuf,
    user: User,
    other: Option<User>,
}

impl ServerFlow {
    fn create(w: &mut World, bin: &Path, with_other: bool) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let program = bin.join(if cfg!(windows) {
            "zodchi-server.exe"
        } else {
            "zodchi-server"
        });
        let cwd = env::current_dir()?;
        let data = w.dir.join("server-data");
        let temp = w.dir.join("tmp");
        fs::create_dir_all(&temp)?;
        let temp = temp
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other("fixture temporary directory is not UTF-8"))?;
        let user = User::add(w, &program, &data, &cwd, &temp, "Flow user")?;
        let other = if with_other {
            Some(User::add(w, &program, &data, &cwd, &temp, "Other user")?)
        } else {
            None
        };
        Ok(Self {
            flow,
            program,
            cwd,
            data,
            temp,
            user,
            other,
            token_file: w.dir.join("flow-token"),
        })
    }

    fn with_server(
        &self,
        w: &mut World,
        run: impl FnOnce(&mut World, SocketAddr) -> io::Result<()>,
    ) -> io::Result<()> {
        let checkout = w.checkout()?;
        let argv = [
            "serve",
            "--listen",
            "127.0.0.1:0",
            "--data",
            self.data
                .to_str()
                .ok_or_else(|| io::Error::other("server data path is not UTF-8"))?,
        ];
        let stdout = w.dir.join("server.stdout");
        let stderr = w.dir.join("server.stderr");
        // World commands wait for exit. The server stays in the foreground while
        // the flow commands run, so reserve its trace position before spawning.
        let index = w.commands.len();
        w.commands.push(json!({
            "program": self.program, "argv": argv, "cwd": self.cwd,
            "code": null, "stdout": null, "stderr": null, "timedOut": false,
        }));
        let launch = (|| {
            let mut command = Command::new(&self.program);
            command
                .args(argv)
                .current_dir(&self.cwd)
                .env("HOME", &w.home)
                .env("USERPROFILE", &w.home)
                .env("ZODCHI_HOME", &w.zhome)
                .env("CODEX_HOME", &w.codex)
                .env("ZODCHI_ROLES", checkout.join("roles"))
                .env("ZODCHI_CODEX_BIN", selected_codex_fixture(true)?)
                .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .env_remove("ZODCHI_FLOW_CUT")
                .envs(temp_env(&self.temp))
                .stdin(Stdio::null())
                .stdout(fs::File::create(&stdout)?)
                .stderr(fs::File::create(&stderr)?);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            command.spawn().map(ServerProcess)
        })();
        let mut server = match launch {
            Ok(server) => server,
            Err(error) => {
                w.commands[index]["error"] = json!(error.to_string());
                return Err(error);
            }
        };

        let readiness = server.ready(&stdout, &stderr);
        if let Err(error) = &readiness {
            w.commands[index]["timedOut"] = json!(error.kind() == io::ErrorKind::TimedOut);
            w.commands[index]["error"] = json!(error.to_string());
        }
        let result = readiness.and_then(|address| {
            self.write_token(&self.user)?;
            self.configure_flow(w, &format!("http://{address}"))?;
            run(w, address)
        });
        let capture = (|| {
            let (status, killed) = server.stop()?;
            let out = fs::read(stdout)?;
            let err = fs::read(stderr)?;
            let entry = &mut w.commands[index];
            entry["code"] = json!(status.code());
            entry["terminatedByHarness"] = json!(killed);
            entry["stdout"] = json!(String::from_utf8_lossy(&out));
            entry["stderr"] = json!(String::from_utf8_lossy(&err));
            entry["stdoutBytes"] = json!(out);
            entry["stderrBytes"] = json!(err);
            if !killed && !status.success() {
                return Err(server_exit(
                    status,
                    entry["stderr"].as_str().unwrap_or_default(),
                ));
            }
            Ok(())
        })();
        if let Err(error) = &capture {
            w.commands[index]["error"] = json!(error.to_string());
        }
        result.and(capture)
    }

    fn configure_flow(&self, w: &World, origin: &str) -> io::Result<()> {
        let config = json!({"server": origin, "tokenFile": self.token_file});
        fs::write(w.zhome.join("flow.json"), serde_json::to_vec(&config)?)
    }

    fn write_token(&self, user: &User) -> io::Result<()> {
        fs::write(&self.token_file, format!("{}\n", user.token))
    }

    fn script_answers(&self) -> io::Result<()> {
        let change = self.flow.modify_from("src/math.mjs", STUB, FIXED)?;
        let dir = self.user.home.join("fake-flow");
        fs::create_dir_all(&dir)?;
        for (step, answer) in [
            (
                "write",
                FlowWorld::patch(vec![change], "clamp keeps x in range"),
            ),
            ("review 1", FlowWorld::review("approved", vec![])),
        ] {
            fs::write(
                dir.join(format!("{}.json", step.replace(' ', "-"))),
                serde_json::to_vec(&answer)?,
            )?;
        }
        Ok(())
    }

    fn args(&self, w: &World) -> io::Result<String> {
        let args = w.dir.join(ARGS_FILE);
        self.flow.args(&args, &json!({}))?;
        Ok(args.to_string_lossy().into_owned())
    }

    fn flow(
        &self,
        w: &mut World,
        exe: &Path,
        flag: &str,
        arg: &str,
        overrides: &[(&str, &str)],
    ) -> io::Result<FlowResult> {
        let argv = ["flow", "code-package", flag, arg].map(str::to_owned);
        let mut env = temp_env(&self.temp).to_vec();
        env.extend_from_slice(overrides);
        let (code, out, err) = w.command_with_env(exe, &argv, &self.flow.repo, &env)?;
        let value = serde_json::from_str(&out).unwrap_or(Value::Null);
        Ok(FlowResult {
            code,
            out,
            err,
            value,
        })
    }

    fn git(&self, w: &mut World, args: &[&str]) -> io::Result<String> {
        let mut argv = vec!["-C".into(), self.flow.repo.to_string_lossy().into_owned()];
        argv.extend(args.iter().map(|arg| (*arg).to_owned()));
        let (code, stdout, _) = w.command(Path::new("git"), &argv, &self.cwd)?;
        if code != 0 {
            return Err(io::Error::other(format!(
                "git {} exited with {code}",
                args.join(" ")
            )));
        }
        Ok(stdout)
    }

    fn no_token(
        &self,
        w: &mut World,
        observations: &mut Observations,
        id: &str,
        results: &[&FlowResult],
    ) -> io::Result<()> {
        let dir = run_dir(w, id);
        let mut leaks = Vec::new();
        journal_leaks(&dir, &dir, &self.user.token, &mut leaks)?;
        leaks.sort();
        equal(
            w,
            observations,
            "journalTokenLeaks",
            json!(leaks),
            json!([]),
            "the token is in no file of the journal",
        )?;
        let output_clean = results
            .iter()
            .all(|res| !res.out.contains(&self.user.token) && !res.err.contains(&self.user.token));
        equal(
            w,
            observations,
            "runOutputHasNoToken",
            json!(output_clean),
            json!(true),
            "the token is in no output of the run",
        )?;
        let log = self.git(w, &["log", "-p", "--all"])?;
        equal(
            w,
            observations,
            "commitLogHasNoToken",
            json!(!log.contains(&self.user.token)),
            json!(true),
            "the token is in no commit",
        )
    }
}

fn journal_leaks(dir: &Path, root: &Path, token: &str, leaks: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            journal_leaks(&path, root, token, leaks)?;
        } else if String::from_utf8_lossy(&fs::read(&path)?).contains(token) {
            leaks.push(path.strip_prefix(root).unwrap().to_owned());
        }
    }
    Ok(())
}

struct ServerProcess(Child);

impl ServerProcess {
    fn ready(&mut self, stdout: &Path, stderr: &Path) -> io::Result<SocketAddr> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Err(server_exit(status, &fs::read_to_string(stderr)?));
            }
            let out = fs::read_to_string(stdout)?;
            if let Some((_, suffix)) = out.split_once("listening on http://") {
                if let Some((address, _)) = suffix.split_once(char::is_whitespace) {
                    return address.parse().map_err(io::Error::other);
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

    fn stop(&mut self) -> io::Result<(ExitStatus, bool)> {
        if let Some(status) = self.0.try_wait()? {
            return Ok((status, false));
        }
        self.0.kill()?;
        let deadline = Instant::now() + LOOKUP_TIMEOUT;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok((status, true));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "server did not exit within 10 s of kill",
                ));
            }
            thread::sleep(POLL);
        }
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
    }
}

fn server_exit(status: ExitStatus, stderr: &str) -> io::Error {
    if status.code() == Some(-1073741502) {
        io::Error::other("zodchi-server STATUS_DLL_INIT_FAILED")
    } else {
        io::Error::other(format!("zodchi-server exited with {status}: {stderr}"))
    }
}

fn wait_for_writer(address: SocketAddr, route: &str, user: &User) -> io::Result<Value> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        let (status, answer) = lookup(address, &user.token, route)?;
        let job = &answer["job"];
        if status == 200
            && job["workerPid"].as_i64().is_some()
            && job["turnStartedAt"].is_string()
            && user.turn("write")?.is_some()
        {
            return Ok(job.clone());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for the server worker to start the journaled write job",
            ));
        }
        thread::sleep(POLL);
    }
}

fn lookup(address: SocketAddr, token: &str, route: &str) -> io::Result<(u16, Value)> {
    let stream = connect(address, LOOKUP_TIMEOUT)?;
    let mut response = BufReader::new(stream);
    // The direct lookup needs one response. HTTP/1.0 permits a close-delimited
    // body and avoids requiring chunk decoding in the test client.
    write!(response.get_mut(),
        "GET {route} HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n")?;
    let (line, _) = read_head(&mut response)?;
    let status = response_status(&line)?;
    let mut body = Vec::new();
    response.read_to_end(&mut body)?;
    Ok((status, serde_json::from_slice(&body)?))
}

#[derive(Clone)]
struct Request {
    method: String,
    path: String,
    status: Option<u16>,
}

impl Request {
    fn matches(&self, method: &str, path: &str, status: u16) -> bool {
        self.method == method && self.path == path && self.status == Some(status)
    }

    fn value(&self) -> Value {
        json!({"method": self.method, "path": self.path, "status": self.status})
    }
}

fn posts(requests: &[Request]) -> Vec<Option<u16>> {
    requests
        .iter()
        .filter(|req| req.method == "POST" && req.path == "/v1/jobs")
        .map(|req| req.status)
        .collect()
}

// Only the loopback server assigned to this fixture is an upstream. Neither
// auth headers nor request or response bodies are part of the observer log.
struct RequestProxy {
    address: SocketAddr,
    state: Arc<Mutex<ProxyState>>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

#[derive(Default)]
struct ProxyState {
    stopped: bool,
    sockets: Vec<TcpStream>,
    requests: Vec<Request>,
}

impl ProxyState {
    fn track(&mut self, stream: &TcpStream) -> io::Result<()> {
        if self.stopped {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "request observer closed",
            ));
        }
        self.sockets.push(stream.try_clone()?);
        Ok(())
    }
}

impl RequestProxy {
    fn start(upstream: SocketAddr) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(Mutex::new(ProxyState::default()));
        let worker_state = Arc::clone(&state);
        let thread = thread::spawn(move || -> io::Result<()> {
            while !worker_state.lock().unwrap().stopped {
                match listener.accept() {
                    Ok((client, _)) => {
                        let result = forward_request(client, upstream, &worker_state);
                        let mut state = worker_state.lock().unwrap();
                        state.sockets.clear();
                        if !state.stopped {
                            result?;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        });
        Ok(Self {
            address,
            state,
            thread: Some(thread),
        })
    }

    fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }

    fn close(&mut self) -> io::Result<()> {
        {
            let mut state = self.state.lock().unwrap();
            state.stopped = true;
            for socket in &state.sockets {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
        if let Some(worker) = self.thread.take() {
            worker
                .join()
                .map_err(|_| io::Error::other("request observer panicked"))??;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.close()
    }
}

impl Drop for RequestProxy {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn connect(address: SocketAddr, timeout: Duration) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

fn read_head(reader: &mut impl BufRead) -> io::Result<(String, Vec<String>)> {
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        match line.as_str() {
            "\r\n" => return Ok((first, headers)),
            "" => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete HTTP head",
                ))
            }
            _ => headers.push(line),
        }
    }
}

fn response_status(line: &str) -> io::Result<u16> {
    line.split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP response status"))
}

fn forward_request(
    client: TcpStream,
    address: SocketAddr,
    state: &Mutex<ProxyState>,
) -> io::Result<()> {
    let timeout = Duration::from_secs(120);
    client.set_nonblocking(false)?;
    client.set_read_timeout(Some(timeout))?;
    client.set_write_timeout(Some(timeout))?;
    state.lock().unwrap().track(&client)?;
    let mut client = BufReader::new(client);
    let (line, headers) = read_head(&mut client)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path), Some(_)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing HTTP request line",
        ));
    };
    let index = {
        let mut state = state.lock().unwrap();
        let index = state.requests.len();
        state.requests.push(Request {
            method: method.into(),
            path: path.into(),
            status: None,
        });
        index
    };

    // These flow commands use curl's file-backed JSON body, with a known
    // Content-Length. A fresh upstream connection handles each request.
    let mut upstream = connect(address, LOOKUP_TIMEOUT)?;
    upstream.set_read_timeout(Some(timeout))?;
    upstream.set_write_timeout(Some(timeout))?;
    state.lock().unwrap().track(&upstream)?;
    upstream.write_all(line.as_bytes())?;
    let mut length = 0;
    for header in &headers {
        let (name, value) = header.split_once(':').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP request header")
        })?;
        if name.eq_ignore_ascii_case("Transfer-Encoding") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected streamed curl request",
            ));
        }
        if name.eq_ignore_ascii_case("Content-Length") {
            length = value.trim().parse::<u64>().map_err(io::Error::other)?;
        }
        if name.eq_ignore_ascii_case("Expect") && value.trim().eq_ignore_ascii_case("100-continue")
        {
            client
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        } else if !name.eq_ignore_ascii_case("Connection") {
            upstream.write_all(header.as_bytes())?;
        }
    }
    upstream.write_all(b"Connection: close\r\n\r\n")?;
    if io::copy(&mut (&mut client).take(length), &mut upstream)? != length {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete HTTP request body",
        ));
    }

    let mut upstream = BufReader::new(upstream);
    let (line, headers) = read_head(&mut upstream)?;
    let status = response_status(&line)?;
    state.lock().unwrap().requests[index].status = Some(status);
    let client = client.get_mut();
    client.write_all(line.as_bytes())?;
    for header in headers {
        client.write_all(header.as_bytes())?;
    }
    client.write_all(b"\r\n")?;
    io::copy(&mut upstream, client)?;
    Ok(())
}
