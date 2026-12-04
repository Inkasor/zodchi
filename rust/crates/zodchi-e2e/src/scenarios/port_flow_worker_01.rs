#[path = "port_flow_worker_01_startup.rs"]
mod startup_confirmation;
use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{git, FlowWorld, FIXED, STUB},
    harness::{selected_codex_fixture, World},
};
use serde_json::{json, Value};
use std::{
    fs::{self, File, FileTimes},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MATH: &str = "src/math.mjs";
const POLL: Duration = Duration::from_millis(25);
const UNTIL: Duration = Duration::from_secs(30);
const SHORT: Duration = Duration::from_secs(10);
const DEAD_PID: u32 = 2147483647;

struct Reply {
    code: i32,
    value: Value,
    out: String,
    err: String,
}

impl From<(i32, String, String)> for Reply {
    fn from((code, out, err): (i32, String, String)) -> Self {
        Self {
            code,
            value: serde_json::from_str(&out).unwrap_or(Value::Null),
            out,
            err,
        }
    }
}

fn argv(args: &[&str]) -> Vec<String> {
    std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

fn call(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    Ok(w.command_with_env(exe, &argv(args), cwd, env)?.into())
}

// The shared command runner uses a fixed 120-second ceiling. These probes
// have their own shorter deadlines, and one must stay in flight across a call.
struct TimedCall {
    child: Child,
    deadline: Instant,
    stdout: PathBuf,
    stderr: PathBuf,
    record: Value,
    status: Option<ExitStatus>,
}

impl TimedCall {
    fn start(
        w: &mut World,
        exe: &Path,
        cwd: &Path,
        args: &[&str],
        env: &[(&str, &str)],
        timeout: Duration,
    ) -> io::Result<Self> {
        let args = argv(args);
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stdout = w.out.join(format!("{n}.timed.stdout"));
        let stderr = w.out.join(format!("{n}.timed.stderr"));
        let mut record = json!({
            "program":exe, "argv":args, "cwd":cwd, "code":null,
            "stdout":null, "stderr":null, "timedOut":false
        });
        let spawn = (|| -> io::Result<Child> {
            let checkout = w.checkout()?;
            Command::new(exe)
                .args(&args)
                .current_dir(cwd)
                .env("HOME", &w.home)
                .env("USERPROFILE", &w.home)
                .env("ZODCHI_HOME", &w.zhome)
                .env("CODEX_HOME", &w.codex)
                .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
                .env("ZODCHI_CODEX_BIN", selected_codex_fixture(true)?)
                .env("ZODCHI_ROLES", checkout.join("roles"))
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .env_remove("ZODCHI_FLOW_CUT")
                .envs(env.iter().copied())
                .stdin(Stdio::null())
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?)
                .spawn()
        })();
        match spawn {
            Ok(child) => Ok(Self {
                child,
                deadline: Instant::now() + timeout,
                stdout,
                stderr,
                record,
                status: None,
            }),
            Err(error) => {
                record["error"] = json!(error.to_string());
                w.commands.push(record);
                Err(error)
            }
        }
    }

    fn poll(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.status.is_none() {
            self.status = self.child.try_wait()?;
            if self.status.is_none() && Instant::now() >= self.deadline {
                self.record["timedOut"] = json!(true);
                self.child.kill()?;
                self.status = Some(self.child.wait()?);
            }
        }
        Ok(self.status)
    }

    fn finish(mut self, w: &mut World) -> io::Result<Reply> {
        let result = (|| {
            let status = loop {
                if let Some(status) = self.poll()? {
                    break status;
                }
                thread::sleep(POLL);
            };
            let code = status.code().unwrap_or(-1);
            self.record["code"] = json!(code);
            let stdout = fs::read(&self.stdout)?;
            let stderr = fs::read(&self.stderr)?;
            self.record["stdoutBytes"] = json!(stdout);
            self.record["stderrBytes"] = json!(stderr);
            let out = String::from_utf8_lossy(&stdout).into_owned();
            let err = String::from_utf8_lossy(&stderr).into_owned();
            self.record["stdout"] = json!(out);
            self.record["stderr"] = json!(err);
            if self.record["timedOut"] == true {
                return Err(io::Error::other("command timed out"));
            }
            if code == -1073741502 {
                return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
            }
            Ok(Reply::from((code, out, err)))
        })();
        if let Err(error) = &result {
            self.record["error"] = json!(error.to_string());
        }
        w.commands.push(std::mem::take(&mut self.record));
        result
    }
}

impl Drop for TimedCall {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn timed(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    timeout: Duration,
) -> io::Result<Reply> {
    TimedCall::start(w, exe, cwd, args, env, timeout)?.finish(w)
}

fn check(w: &mut World, message: &str, passed: bool) -> io::Result<()> {
    w.assertion(message.into(), passed)
}

fn eq(w: &mut World, message: &str, actual: Value, expected: Value) -> io::Result<()> {
    check(w, message, actual == expected)
}

fn until(
    w: &mut World,
    message: &str,
    deadline: Instant,
    mut probe: impl FnMut() -> io::Result<bool>,
) -> io::Result<()> {
    loop {
        if probe()? {
            return check(w, message, true);
        }
        if Instant::now() >= deadline {
            return check(w, message, false);
        }
        thread::sleep(POLL);
    }
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("fixture path is not UTF-8"))
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing string field {name}")))
}

fn key<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    let text = field(value, name)?;
    if text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Ok(text)
    } else {
        Err(io::Error::other(format!("invalid fixture key {name}")))
    }
}

fn rows(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other("expected JSON array"))
}

fn columns(value: &Value, fields: &[&str]) -> io::Result<Value> {
    Ok(Value::Array(
        rows(value)?
            .iter()
            .map(|row| Value::Array(fields.iter().map(|field| row[*field].clone()).collect()))
            .collect(),
    ))
}

fn put_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn dirs(path: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(path)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

#[derive(PartialEq, Eq)]
enum TreeState {
    Directory(SystemTime, Vec<(String, TreeState)>),
    File(SystemTime, Vec<u8>),
}

fn tree(path: &Path) -> io::Result<TreeState> {
    let stat = fs::metadata(path)?;
    let mtime = stat.modified()?;
    if stat.is_dir() {
        let entries = dirs(path)?
            .into_iter()
            .map(|name| {
                let child = tree(&path.join(&name))?;
                Ok((name, child))
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(TreeState::Directory(mtime, entries))
    } else {
        Ok(TreeState::File(mtime, fs::read(path)?))
    }
}

fn journal(w: &World, id: &str) -> PathBuf {
    w.zhome.join("flows").join(id)
}

fn claim(f: &FlowWorld) -> io::Result<Value> {
    Ok(f.claim()?.unwrap_or(Value::Null))
}

fn patch(f: &FlowWorld, before: &str, after: &str) -> io::Result<()> {
    f.answer(
        "write",
        &FlowWorld::patch(
            vec![f.modify_from(MATH, before, after)?],
            "clamp keeps x in range",
        ),
    )
}

fn blocked(question: &str) -> Value {
    let mut result = FlowWorld::patch(vec![], "clamp keeps x in range");
    result["status"] = json!("blocked");
    result["questions"] = json!([question]);
    result
}

fn start(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    name: &str,
    extra: Value,
    detach: bool,
    env: &[(&str, &str)],
) -> io::Result<Reply> {
    let file = w.dir.join(name);
    f.args(&file, &extra)?;
    let mut args = vec!["code-package", "--args", path_text(&file)?];
    if detach {
        args.push("--detach");
    }
    call(w, exe, &f.repo, &args, env)
}

fn with_fixture(
    w: &mut World,
    name: &str,
    run: impl FnOnce(&mut World) -> io::Result<()>,
) -> io::Result<()> {
    let mut next = w.next_fixture(name)?;
    let result = run(&mut next);
    w.commands = next.commands;
    w.assertions = next.assertions;
    result
}

fn read_caller(
    w: &mut World,
    exe: &Path,
    home: &Path,
    args: &[&str],
    cut: Option<&str>,
) -> io::Result<Reply> {
    let cwd = w.dir.clone();
    let cut = cut.map(|name| ("ZODCHI_FLOW_CUT", name));
    read_caller_at(w, exe, home, &cwd, args, cut.as_slice())
}

fn read_caller_at(
    w: &mut World,
    exe: &Path,
    home: &Path,
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> io::Result<Reply> {
    let mut env = vec![("ZODCHI_HOME", path_text(home)?)];
    env.extend_from_slice(extra_env);
    let mut reply = timed(w, exe, cwd, args, &env, SHORT)?;
    if args.first() == Some(&"wait") {
        // wait results carry the printed-at stamp; check its shape, then compare the rest exactly.
        let mut stamped = true;
        let mut strip = |row: &mut Value| {
            if let Some(object) = row.as_object_mut() {
                match object.remove("printedAt") {
                    Some(stamp) => stamped &= stamp["utc"].is_string(),
                    None => stamped = false,
                }
            }
        };
        if reply.value.get("runId").is_some() {
            strip(&mut reply.value);
        }
        if let Some(runs) = reply.value.get_mut("runs").and_then(Value::as_array_mut) {
            runs.iter_mut().for_each(&mut strip);
        }
        check(w, "wait results carry a printed-at stamp", stamped)?;
    }
    Ok(reply)
}

#[derive(Default)]
struct ReaderSeed<'a> {
    workflow: Option<&'a str>,
    label: Option<&'a str>,
    times: Option<(u64, u64)>,
    result: Option<(Value, Option<u64>)>,
    owner: Option<(&'a str, u32)>,
    tail: &'a str,
    isolated: bool,
}

fn put_seed(dir: &Path, name: &str, text: &str, time: Option<u64>) -> io::Result<()> {
    let file = dir.join(name);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&file, text)?;
    if let Some(ms) = time {
        let time = UNIX_EPOCH + Duration::from_millis(ms);
        File::options()
            .write(true)
            .open(file)?
            .set_times(FileTimes::new().set_accessed(time).set_modified(time))?;
    }
    Ok(())
}

fn seed(
    home: &Path,
    repo: &Path,
    id: &str,
    events: String,
    settings: ReaderSeed<'_>,
) -> io::Result<PathBuf> {
    let dir = home.join("flows").join(id);
    let mut run = json!({
        "runId":id, "workflow":settings.workflow.unwrap_or("code-package"), "repo":repo,
    });
    if let Some(label) = settings.label {
        run["label"] = json!(label);
    }
    run["inputs"] = json!({"args":{"isolated":settings.isolated}});
    put_seed(
        &dir,
        "run.json",
        &run.to_string(),
        settings.times.map(|time| time.0),
    )?;
    put_seed(
        &dir,
        "events.jsonl",
        &format!("{events}\n{}", settings.tail),
        settings.times.map(|time| time.1),
    )?;
    if let Some((value, at)) = settings.result {
        put_seed(&dir, "result.json", &value.to_string(), at)?;
    }
    if let Some((name, pid)) = settings.owner {
        put_seed(&dir, name, &json!({"pid":pid}).to_string(), None)?;
    }
    Ok(dir)
}

fn now_ms() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis() as u64)
}

// Parse the UTC timestamps printed by the CLI, including fractional seconds.
fn utc_ms(text: &str) -> Option<u64> {
    if !text.ends_with('Z') {
        return None;
    }
    let at =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(at.unix_timestamp_nanos() / 1_000_000).ok()
}

fn reader_homes(home: &Path, second: &Path) -> io::Result<[TreeState; 2]> {
    Ok([tree(home)?, tree(second)?])
}

#[cfg(unix)]
fn link_worktree(target: &Path, alias: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, alias).map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            io::Error::new(
                error.kind(),
                format!("Worktree alias prerequisite: {error}"),
            )
        } else {
            error
        }
    })
}

#[cfg(windows)]
fn link_worktree(target: &Path, alias: &Path) -> io::Result<()> {
    // Node provides junction creation on Windows without symlink privileges.
    let output = Command::new("node")
        .args([
            "-e",
            "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
            "--",
        ])
        .arg(target)
        .arg(alias)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(-1073741502) {
        return Err(io::Error::other(
            "STATUS_DLL_INIT_FAILED creating worktree alias with node",
        ));
    }
    if stderr.contains("EPERM") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("Worktree alias prerequisite: {stderr}"),
        ));
    }
    Err(io::Error::other(format!(
        "Cannot create worktree alias: {stderr}"
    )))
}

fn scoped_journal_readers(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    home: &Path,
    newest: u64,
) -> io::Result<()> {
    let cwd = w.dir.clone();
    let second_repo = cwd.join("independent-checkout");
    git(
        &cwd,
        &[
            "clone",
            "--quiet",
            "--local",
            path_text(&f.repo)?,
            path_text(&second_repo)?,
        ],
    )?;
    check(
        w,
        "the independent checkout starts at the same commit",
        git(&second_repo, &["rev-parse", "HEAD"])? == f.base,
    )?;
    let worktree = cwd.join("linked-worktree");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            path_text(&worktree)?,
            &f.base,
        ],
    )?;
    check(
        w,
        "the linked worktree starts at the same commit",
        git(&worktree, &["rev-parse", "HEAD"])? == f.base,
    )?;
    let alias = cwd.join("worktree-alias");
    link_worktree(&worktree, &alias)?;
    let foreign = seed(
        home,
        &second_repo,
        "foreign",
        json!({"kind":"intent", "step":"write"}).to_string(),
        ReaderSeed {
            times: Some((newest, newest)),
            ..Default::default()
        },
    )?;
    let waiting_at = newest - 8 * 86_400_000;
    let old_waiting = seed(
        home,
        &worktree,
        "old-waiting",
        json!({"kind":"waiting", "step":"write", "question":"Still waiting?"}).to_string(),
        ReaderSeed {
            times: Some((waiting_at, waiting_at)),
            ..Default::default()
        },
    )?;
    let alias_path = path_text(&alias)?;
    let relative_alias = format!(".{}worktree-alias", std::path::MAIN_SEPARATOR);
    let selected = read_caller(w, exe, home, &["runs", "--repo", &relative_alias], None)?;
    let selected_rows = rows(&selected.value)?;
    let has = |id: &str| selected_rows.iter().any(|entry| entry["runId"] == id);
    check(
        w,
        "runs uses the common Git directory across the main checkout, linked worktree and relative alias",
        selected.code == 0 && has("old-waiting") && has("fresh") && !has("foreign"),
    )?;
    let other = read_caller(
        w,
        exe,
        home,
        &["runs", "--repo", path_text(&second_repo)?],
        None,
    )?;
    eq(
        w,
        "an independent checkout of the same commit has its own runs",
        json!([other.code, columns(&other.value, &["runId"])?]),
        json!([0, [["foreign"]]]),
    )?;
    let attention = read_caller(
        w,
        exe,
        home,
        &["attention", "--repo", alias_path, "--json"],
        None,
    )?;
    eq(
        w,
        "attention filters by repository and preserves oldest-first JSON ordering",
        json!([attention.code, columns(&attention.value, &["runId"])?]),
        json!([
            2,
            [
                ["dead"],
                ["old-waiting"],
                ["stale"],
                ["candidate"],
                ["awaiting"]
            ]
        ]),
    )?;
    let aged = row(&attention.value, "old-waiting")?;
    eq(
        w,
        "an eight-day-old waiting run stays visible and is marked old",
        json!([
            utc_ms(field(aged, "lastWriteAt")?),
            aged["ageDays"],
            aged["old"]
        ]),
        json!([waiting_at, 8, true]),
    )?;
    check(
        w,
        "only old waiting runs get the old marker",
        rows(&attention.value)?
            .iter()
            .filter(|entry| entry["runId"] != "old-waiting")
            .all(|entry| entry["old"] == false),
    )?;
    let live = read_caller(
        w,
        exe,
        home,
        &["runs", "--repo", alias_path, "--live"],
        None,
    )?;
    eq(
        w,
        "runs --live includes only live workers",
        json!([live.code, columns(&live.value, &["runId"])?]),
        json!([0, [["fresh"], ["stale"]]]),
    )?;
    let hint = "4 runs need attention: zodchi flow attention";
    check(
        w,
        "runs --live counts only omitted attention rows from the selected repository",
        live.err.contains(hint),
    )?;
    let waited = read_caller(
        w,
        exe,
        home,
        &["wait", "--all", "--repo", alias_path, "--timeout-min", "0"],
        None,
    )?;
    check(
        w,
        "wait --all scopes its attention hint to the selected repository",
        waited.code == 3 && waited.err.contains(hint),
    )?;
    let ceiling = cwd
        .parent()
        .ok_or_else(|| io::Error::other("fixture has no parent"))?;
    for command in ["runs", "attention"] {
        let result = read_caller_at(
            w,
            exe,
            home,
            &cwd,
            &[command, "--repo", path_text(&cwd)?],
            &[("GIT_CEILING_DIRECTORIES", path_text(ceiling)?)],
        )?;
        check(
            w,
            "a non-repository directory is a wrong call",
            result.code == 1,
        )?;
    }

    let live_text = read_caller(
        w,
        exe,
        home,
        &["runs", "--repo", alias_path, "--live", "--short"],
        None,
    )?;
    let live_status = read_caller(w, exe, home, &["status", "fresh", "--short"], None)?;
    // Text views open with the printed-at stamp ("at HH:MM local … · HH:MM UTC").
    let unstamped = |text: &str| -> Vec<String> {
        text.trim_end()
            .lines()
            .filter(|line| !line.starts_with("at "))
            .map(str::to_owned)
            .collect()
    };
    let lines = unstamped(&live_text.out);
    let status_lines = unstamped(&live_status.out);
    check(
        w,
        "runs --short uses the short status line for each selected run",
        live_text.code == 0
            && lines.len() == 2
            && status_lines.len() == 1
            && lines[0] == status_lines[0]
            && live_text
                .out
                .contains("stale  code-package  running  review r1"),
    )?;
    let attention_text = read_caller(
        w,
        exe,
        home,
        &["attention", "--repo", alias_path, "--short"],
        None,
    )?;
    let lines: Vec<_> = attention_text.out.trim_end().lines().collect();
    let heading = lines.iter().position(|line| *line == "older than 7 days:");
    check(
        w,
        "attention --short puts old rows last, with the cause and indented commands",
        attention_text.code == 2
            && heading.is_some_and(|index| {
                index > 0
                    && lines[0].starts_with("dead  code-package  interrupted  writer")
                    && lines.get(index + 1).is_some_and(|line| {
                        line.starts_with("old-waiting  code-package  waiting  writer")
                            && line.contains("Still waiting?")
                    })
                    && lines.get(index + 2)
                        == Some(&"  zodchi flow reply old-waiting --file <text>")
            }),
    )?;

    scoped_integration(w, f, exe, home, alias_path)?;
    fs::remove_dir_all(foreign)?;
    fs::remove_dir_all(old_waiting)
}

fn scoped_integration(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    home: &Path,
    alias: &str,
) -> io::Result<()> {
    let reference = "refs/zodchi/integration/attention";
    let root = f.repo.canonicalize()?;
    let key_input = w.dir.join("integration-key.txt");
    fs::write(&key_input, format!("{}\n{reference}", path_text(&root)?))?;
    let digest = zodchi_flow_engine::video_media::stamp(&key_input).map_err(io::Error::other)?;
    fs::remove_file(key_input)?;
    let integration = home.join("integrations").join(field(&digest, "sha256")?);
    fs::create_dir_all(&integration)?;
    let state_file = integration.join("state.json");
    let candidate = "candidate";
    let item = json!({"runId":candidate, "commit":f.base});
    let mut state = json!({
        "reference":reference, "base":f.base, "tip":f.base, "status":"green",
        "integrated":[], "pending":item,
    });
    put_json(&state_file, &state)?;
    let attention = ["attention", "--repo", alias];
    let pending = read_caller(w, exe, home, &attention, None)?;
    check(
        w,
        "a pending integration has not taken the candidate",
        row(&pending.value, candidate)?["kind"] == "candidate",
    )?;
    git(&f.repo, &["update-ref", reference, &f.base])?;
    state["integrated"] = json!([item]);
    state["pending"] = Value::Null;
    put_json(&state_file, &state)?;
    let integrated = read_caller(w, exe, home, &attention, None)?;
    let candidate_rows = Value::Array(
        rows(&integrated.value)?
            .iter()
            .filter(|entry| entry["runId"] == candidate)
            .cloned()
            .collect(),
    );
    eq(
        w,
        "a recorded integration replaces apply with a single landing action",
        columns(&candidate_rows, &["kind", "cause", "commands"])?,
        json!([[
            "integrated",
            format!("Integrated into {reference}, awaiting landing"),
            [format!("zodchi flow land {reference}")]
        ]]),
    )?;
    let land = read_caller_at(w, exe, home, &f.repo, &["land", reference], &[])?;
    eq(
        w,
        "land records a successful fast-forward",
        json!([land.code, land.value["status"]]),
        json!([0, "landed"]),
    )?;
    let landed = read_caller(w, exe, home, &attention, None)?;
    check(
        w,
        "the landed candidate leaves the queue",
        rows(&landed.value)?
            .iter()
            .all(|entry| entry["runId"] != candidate),
    )
}

fn journal_readers(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    obs: &mut Observations,
) -> io::Result<()> {
    let home = w.dir.join("reader-home");
    fs::create_dir(&home)?;
    let empty = read_caller(w, exe, &home, &["runs"], None)?;
    eq(
        w,
        "a home without a flows directory has no runs",
        json!([empty.code, empty.value]),
        json!([0, []]),
    )?;
    let empty = read_caller(w, exe, &home, &["attention", "--json"], None)?;
    eq(
        w,
        "attention is empty in a new home",
        json!([empty.code, empty.value]),
        json!([0, []]),
    )?;
    check(
        w,
        "runs does not create a flows directory",
        !home.join("flows").try_exists()?,
    )?;

    let newest = (now_ms()? / 1000 - 30) * 1000;
    let old = newest - 7_200_000;
    let leap_day = utc_ms("2020-02-29T12:34:56.500Z").unwrap();
    let live_pid = std::process::id();
    let finished = json!({"kind":"finished", "step":"result"});
    let approved = json!({"approved":true});
    seed(
        &home,
        &f.repo,
        "done",
        finished.to_string(),
        ReaderSeed {
            label: Some("approved fixture"),
            times: Some((newest - 20_000, newest - 10_000)),
            result: Some((approved.clone(), Some(newest))),
            ..Default::default()
        },
    )?;
    seed(
        &home,
        &f.repo,
        "awaiting",
        json!({
            "kind":"waiting", "step":"review 1", "decisions":["Pick a boundary"],
            "question":"Which boundary?", "next":"Reply and resume this run."
        })
        .to_string(),
        ReaderSeed {
            times: Some((newest - 10_000, newest)),
            ..Default::default()
        },
    )?;
    let no_live = read_caller(w, exe, &home, &["wait", "--all"], None)?;
    check(
        w,
        "wait --all keeps its error exit when no workers are live",
        no_live.code == 1,
    )?;
    check(
        w,
        "wait --all hints about attention even when no workers are live",
        no_live.err.contains("No live runs to wait for.")
            && no_live
                .err
                .contains("1 runs need attention: zodchi flow attention"),
    )?;

    seed(
        &home,
        &f.repo,
        "fresh",
        json!({"kind":"intent", "step":"write"}).to_string(),
        ReaderSeed {
            label: Some("live fixture"),
            times: Some((newest - 60_000, newest - 70_000)),
            owner: Some(("lock/owner.json", live_pid)),
            tail: "{\"kind\":",
            ..Default::default()
        },
    )?;
    seed(
        &home,
        &f.repo,
        "damaged",
        "{bad event".into(),
        ReaderSeed {
            label: Some("broken fixture"),
            times: Some((newest - 120_000, newest - 120_000)),
            ..Default::default()
        },
    )?;
    let stale = seed(
        &home,
        &f.repo,
        "stale",
        json!({"kind":"intent", "step":"review 1"}).to_string(),
        ReaderSeed {
            times: Some((old - 10_000, old)),
            owner: Some(("worker.json", live_pid)),
            ..Default::default()
        },
    )?;
    put_seed(&stale, "worker.log", "Fresh worker output", None)?;
    seed(
        &home,
        &f.repo,
        "dead",
        json!({"kind":"intent", "step":"write"}).to_string(),
        ReaderSeed {
            times: Some((leap_day - 10_000, leap_day)),
            owner: Some(("worker.json", DEAD_PID)),
            ..Default::default()
        },
    )?;
    let isolated = || ReaderSeed {
        isolated: true,
        times: Some((newest - 5_000, newest - 5_000)),
        result: Some((approved.clone(), Some(newest - 5_000))),
        ..Default::default()
    };
    let candidate = seed(
        &home,
        &f.repo,
        "candidate",
        finished.to_string(),
        isolated(),
    )?;
    let applied = seed(
        &home,
        &f.repo,
        "applied",
        format!(
            "{finished}\n{}",
            json!({
                "kind":"application finished", "result":{"status":"applied"}
            })
        ),
        isolated(),
    )?;
    let attention = read_caller(w, exe, &home, &["attention", "--json"], None)?;
    eq(
        w,
        "attention orders actionable and stale runs oldest first and excludes applied candidates",
        json!([
            attention.code,
            columns(&attention.value, &["runId", "kind"])?
        ]),
        json!([
            2,
            [
                ["dead", "interrupted"],
                ["stale", "stale"],
                ["candidate", "candidate"],
                ["awaiting", "waiting"]
            ]
        ]),
    )?;
    let commands: Vec<_> = ["awaiting", "dead", "candidate"]
        .iter()
        .map(|id| row(&attention.value, id).map(|entry| entry["commands"].clone()))
        .collect::<io::Result<_>>()?;
    eq(
        w,
        "attention gives exact reply, resume, close and apply commands",
        json!(commands),
        json!([
            [
                "zodchi flow reply awaiting --file <text>",
                "zodchi flow code-package --resume awaiting",
                "zodchi flow close awaiting --reason <text>"
            ],
            [
                "zodchi flow code-package --resume dead",
                "zodchi flow close dead --reason <text>"
            ],
            ["zodchi flow apply candidate"],
        ]),
    )?;
    scoped_journal_readers(w, f, exe, &home, newest)?;
    fs::remove_dir_all(candidate)?;
    fs::remove_dir_all(applied)?;

    let before = reader_homes(&home, &w.home)?;
    let before_list = now_ms()?;
    let listed = read_caller(w, exe, &home, &["runs"], None)?;
    let after_list = now_ms()?;
    check(w, "a damaged journal does not fail runs", listed.code == 0)?;
    check(w, "runs prints one JSON array", listed.value.is_array())?;
    let fields = [
        "runId", "workflow", "label", "status", "step", "live", "waiting", "stale",
    ];
    let listed_fields = columns(&listed.value, &fields)?;
    eq(
        w,
        "runs reports the journal status and liveness in newest-first order with ties broken by run ID",
        listed_fields.clone(),
        json!([
            [
                "awaiting",
                "code-package",
                null,
                "waiting",
                "review 1",
                false,
                "decision",
                false
            ],
            [
                "done",
                "code-package",
                "approved fixture",
                "finished",
                "result",
                false,
                null,
                false
            ],
            [
                "fresh",
                "code-package",
                "live fixture",
                "running",
                "write",
                true,
                null,
                false
            ],
            [
                "damaged",
                "code-package",
                "broken fixture",
                null,
                null,
                false,
                null,
                false
            ],
            [
                "stale",
                "code-package",
                null,
                "running",
                "review 1",
                true,
                null,
                true
            ],
            [
                "dead",
                "code-package",
                null,
                "interrupted",
                "write",
                false,
                null,
                false
            ],
        ]),
    )?;
    let listed_rows = rows(&listed.value)?;
    for (entry, time) in listed_rows.iter().zip([
        newest,
        newest,
        newest - 60_000,
        newest - 120_000,
        old,
        leap_day,
    ]) {
        let id = field(entry, "runId")?;
        let at = field(entry, "lastWriteAt")?;
        let age = entry["secondsSinceLastWrite"].as_u64();
        let same_time = utc_ms(at) == Some(time);
        let age_in_bounds = age.is_some_and(|age| {
            ((before_list - time) / 1000..=(after_list - time) / 1000).contains(&age)
        });
        observe(
            w,
            obs,
            &format!("{id}JournalAge"),
            json!({"timestampMatches":same_time, "ageInBounds":age_in_bounds}),
        );
        check(
            w,
            &format!("{id} has the UTC timestamp of its newest journal file"),
            same_time,
        )?;
        check(
            w,
            &format!("{id} reports the whole-second age of that file"),
            age_in_bounds,
        )?;
    }
    check(w, "only the damaged journal gets an error, and the incomplete write on the live run is ignored",
        contains(&listed_rows[3]["error"], "broken at line 1")
        && listed_rows.iter().enumerate().all(|(i, item)| i == 3 || item.get("error") == Some(&Value::Null)))?;
    let active = read_caller(w, exe, &home, &["runs", "--active"], None)?;
    eq(
        w,
        "runs --active includes live and waiting runs in the same order",
        json!([active.code, columns(&active.value, &fields)?]),
        json!([0, [listed_fields[0], listed_fields[2], listed_fields[4]]]),
    )?;
    check(
        w,
        "runs --active hints about the omitted interrupted run",
        active
            .err
            .contains("1 runs need attention: zodchi flow attention"),
    )?;
    let after_runs = reader_homes(&home, &w.home)?;
    unchanged(
        w,
        obs,
        "runsLeavesHomesUnchanged",
        "runs leaves all file hashes and mtimes in the fixture homes unchanged",
        after_runs == before,
    )?;

    let done = read_caller(w, exe, &home, &["wait", "fresh", "done"], None)?;
    eq(
        w,
        "wait returns immediately for an approved run even when another named run is live",
        json!([done.code, done.value]),
        json!([0, {"runId":"done", "workflow":"code-package", "label":"approved fixture", "status":"finished", "step":"result", "waiting":null}]),
    )?;
    let waiting = read_caller(w, exe, &home, &["wait", "awaiting"], None)?;
    eq(
        w,
        "wait immediately reports the owner decision and the recorded next action",
        json!([waiting.code, waiting.value]),
        json!([2, {"runId":"awaiting", "workflow":"code-package", "label":null, "status":"waiting", "step":"review 1",
            "waiting":"decision", "question":"Which boundary?", "next":"Reply and resume this run."}]),
    )?;
    check(
        w,
        "wait hints about other attention items",
        waiting
            .err
            .contains("2 runs need attention: zodchi flow attention"),
    )?;
    let dead = read_caller(w, exe, &home, &["wait", "dead"], None)?;
    eq(
        w,
        "a dead worker is an immediate unapproved end",
        json!([dead.code, dead.value["status"]]),
        json!([2, "interrupted"]),
    )?;
    let started = Instant::now();
    let timeout = read_caller(
        w,
        exe,
        &home,
        &["wait", "--all", "--timeout-min", "0.05"],
        None,
    )?;
    let elapsed = started.elapsed() >= Duration::from_millis(2900);
    eq(
        w,
        "a fractional timeout returns current rows for all initially live runs",
        json!([
            timeout.code,
            columns(&timeout.value["runs"], &["runId", "status"])?
        ]),
        json!([3, [["fresh", "running"], ["stale", "running"]]]),
    )?;
    unchanged(
        w,
        obs,
        "waitLetsThreeSecondTimeoutElapse",
        "wait lets the three-second timeout elapse",
        elapsed,
    )?;
    for args in [
        &["runs", "--active", "extra"][..],
        &["runs", "--args"],
        &["wait", "unknown-run"],
        &["wait", "done", "extra"],
        &["wait", "--all", "done"],
        &["wait", "done", "--timeout-min", "NaN"],
    ] {
        let wrong = read_caller(w, exe, &home, args, None)?;
        check(
            w,
            &format!("{} is a wrong call", args.join(" ")),
            wrong.code == 1,
        )?;
    }
    let after_wait = reader_homes(&home, &w.home)?;
    unchanged(
        w,
        obs,
        "waitLeavesHomesUnchanged",
        "wait also leaves the fixture homes unchanged",
        after_wait == before,
    )?;

    seed(
        &home,
        &f.repo,
        "finished-live-owner",
        finished.to_string(),
        ReaderSeed {
            result: Some((approved, None)),
            owner: Some(("worker.json", live_pid)),
            ..Default::default()
        },
    )?;
    seed(
        &home,
        &f.repo,
        "closed-live-owner",
        [
            json!({"kind":"waiting", "step":"write", "question":"Which boundary?"}),
            json!({"kind":"closed", "step":"write"}),
            json!({"kind":"finished", "verdict":"closed"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n"),
        ReaderSeed {
            result: Some((json!({"verdict":"closed"}), None)),
            owner: Some(("worker.json", live_pid)),
            ..Default::default()
        },
    )?;
    let terminal = read_caller(w, exe, &home, &["runs"], None)?;
    let closed = row(&terminal.value, "closed-live-owner")?;
    let finished_row = row(&terminal.value, "finished-live-owner")?;
    eq(
        w,
        "runs retains terminal rows even with a live-looking owner",
        json!([
            [closed["status"], closed["live"]],
            [finished_row["status"], finished_row["live"]]
        ]),
        json!([["closed", true], ["finished", true]]),
    )?;
    let active = read_caller(w, exe, &home, &["runs", "--active"], None)?;
    let ids = rows(&active.value)?;
    let has_id = |id: &str| ids.iter().any(|entry| entry["runId"] == id);
    check(w, "runs --active keeps waiting and live runs but excludes closed and finished runs with live-looking owners",
        active.code == 0 && has_id("awaiting") && has_id("fresh")
        && !has_id("closed-live-owner") && !has_id("finished-live-owner"))?;
    for (workflow, result) in [
        ("candidate-acceptance", json!({"verdict":"pass"})),
        ("ops-script", json!({"ready":true})),
        ("voiceover", json!({"status":"rendered"})),
        ("youtube-publish", json!({"verdict":"private_verified"})),
    ] {
        seed(
            &home,
            &f.repo,
            workflow,
            finished.to_string(),
            ReaderSeed {
                workflow: Some(workflow),
                result: Some((result, None)),
                ..Default::default()
            },
        )?;
        let success = read_caller(w, exe, &home, &["wait", workflow], None)?;
        eq(
            w,
            &format!("{workflow} reports its recorded success"),
            json!([success.code, success.value["status"]]),
            json!([0, "finished"]),
        )?;
    }
    seed(
        &home,
        &f.repo,
        "changes",
        finished.to_string(),
        ReaderSeed {
            result: Some((
                json!({"verdict":"changes_requested", "next":"Resolve the findings."}),
                None,
            )),
            ..Default::default()
        },
    )?;
    let changes = read_caller(w, exe, &home, &["wait", "changes"], None)?;
    eq(
        w,
        "wait reports a finished but unapproved result and its next action",
        json!([changes.code, changes.value["status"], changes.value["next"]]),
        json!([2, "finished", "Resolve the findings."]),
    )?;

    let ops = "ops-to-close";
    let ops_dir = seed(
        &home,
        &f.repo,
        ops,
        json!({"kind":"waiting", "step":"dry 0"}).to_string(),
        ReaderSeed {
            workflow: Some("ops-script"),
            owner: Some(("lock/owner.json", DEAD_PID)),
            ..Default::default()
        },
    )?;
    let reason = "The operator withdrew the request.";
    let cut = read_caller(
        w,
        exe,
        &home,
        &["cancel", ops, "--reason", reason],
        Some("flow close claim"),
    )?;
    check(
        w,
        "cancel on an inactive run starts closure and can be interrupted",
        cut.code == 75,
    )?;
    let recovered = read_caller(
        w,
        exe,
        &home,
        &["ops-script", "--resume", ops, "--detach"],
        None,
    )?;
    eq(
        w,
        "resume completes closure before loading workflow inputs",
        json!([
            recovered.code,
            recovered.value["verdict"],
            recovered.value["stoppedAt"],
            recovered.value["reason"]
        ]),
        json!([2, "closed", "dry 0", reason]),
    )?;
    unchanged(
        w,
        obs,
        "closedWorkflowReleasesLock",
        "a closed workflow releases its own run lock",
        !ops_dir.join("lock").try_exists()?,
    )?;
    let waited = read_caller(w, exe, &home, &["wait", ops], None)?;
    eq(
        w,
        "wait reports closure as an unapproved end",
        json!([waited.code, waited.value["status"]]),
        json!([2, "closed"]),
    )?;
    receipt_stop(w, exe, obs, &home, &f.repo, live_pid)?;
    legacy_stop(w, exe, obs, &home, &f.repo, old)
}

fn contains(value: &Value, needle: &str) -> bool {
    value.as_str().is_some_and(|text| text.contains(needle))
}

fn row<'a>(value: &'a Value, id: &str) -> io::Result<&'a Value> {
    rows(value)?
        .iter()
        .find(|item| item["runId"] == id)
        .ok_or_else(|| io::Error::other(format!("missing run {id}")))
}

fn unchanged(
    w: &mut World,
    obs: &mut Observations,
    name: &str,
    message: &str,
    holds: bool,
) -> io::Result<()> {
    observe(w, obs, name, json!(holds));
    check(w, message, holds)
}

fn receipt_stop(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    home: &Path,
    repo: &Path,
    live_pid: u32,
) -> io::Result<()> {
    let id = "receipt-stop";
    let at = "2026-11-28T00:00:00.000Z";
    let dir = seed(
        home,
        repo,
        id,
        json!({"kind":"intent", "step":"write", "seq":1, "at":at}).to_string(),
        ReaderSeed {
            owner: Some(("worker.json", live_pid)),
            ..Default::default()
        },
    )?;
    let watch = |w: &mut World, after: Option<&str>| {
        let mut args = vec!["wait", id, "--on", "stage", "--timeout-min", "0", "--json"];
        if let Some(after) = after {
            args.extend(["--after", after]);
        }
        read_caller(w, exe, home, &args, None)
    };
    let before_stop = watch(w, Some("start"))?;
    eq(
        w,
        "the live run delivers its writer stage",
        json!([
            before_stop.code,
            columns(&before_stop.value["events"], &["kind", "seq"])?
        ]),
        json!([0, [["stage", 1]]]),
    )?;
    let stage_cursor = field(&before_stop.value, "cursor")?;
    put_seed(
        &dir,
        "worker-result.json",
        &json!({"status":"stopped", "stoppedAt":"worker"}).to_string(),
        utc_ms(at).map(|time| time + 1000),
    )?;
    let live = watch(w, Some(stage_cursor))?;
    eq(
        w,
        "a worker receipt does not report a stop while the owner is live",
        json!([live.code, live.value["cursor"]]),
        json!([3, stage_cursor]),
    )?;
    put_json(&dir.join("worker.json"), &json!({"pid":DEAD_PID}))?;
    let before = reader_homes(home, &w.home)?;
    let expected = json!({"runId":id, "seq":1, "at":at, "workflow":"code-package", "label":null,
        "kind":"stopped", "stage":"writer", "round":0, "attempt":1, "stoppedAt":"worker"});
    let stopped = watch(w, None)?;
    eq(
        w,
        "an initial wait sees a receipt-backed stop without a stop record",
        json!([stopped.code, stopped.value["events"]]),
        json!([2, [expected]]),
    )?;
    let cursor = field(&stopped.value, "cursor")?;
    let expected_text = serde_json::to_string_pretty(&json!({
        "schemaVersion":1, "status":"changed", "events":[expected], "cursor":cursor
    }))? + "\n";
    check(
        w,
        "the JSON watcher preserves the receipt event's byte layout",
        stopped.out == expected_text,
    )?;
    let after_stage = watch(w, Some(stage_cursor))?;
    eq(
        w,
        "a saved stage cursor still sees the receipt-backed stop at the same sequence",
        json!([after_stage.code, after_stage.value["events"]]),
        json!([2, [expected]]),
    )?;
    let cursor = field(&after_stage.value, "cursor")?;
    let caught_up = watch(w, Some(cursor))?;
    eq(
        w,
        "the cursor delivers the receipt-backed stop once",
        json!([caught_up.code, caught_up.value]),
        json!([3, {"schemaVersion":1, "status":"timeout", "events":[], "cursor":cursor}]),
    )?;
    let after = reader_homes(home, &w.home)?;
    unchanged(
        w,
        obs,
        "watchingReceiptLeavesHomesUnchanged",
        "watching a receipt-backed stop leaves the fixture home unchanged",
        after == before,
    )
}

fn legacy_stop(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    home: &Path,
    repo: &Path,
    old: u64,
) -> io::Result<()> {
    let id = "legacy-stop";
    let intent = json!({"kind":"intent", "step":"write"});
    let dir = seed(
        home,
        repo,
        id,
        intent.to_string(),
        ReaderSeed {
            times: Some((old, old)),
            ..Default::default()
        },
    )?;
    put_seed(
        &dir,
        "worker-result.json",
        &json!({"status":"stopped", "stoppedAt":"worker", "next":"Legacy worker advice."})
            .to_string(),
        Some(old + 1000),
    )?;
    let status = ["status", id, "--short", "--json"];
    let from_receipt = read_caller(w, exe, home, &status, None)?;
    let run = &from_receipt.value["run"];
    eq(
        w,
        "a legacy receipt newer than its journal still supplies stop details",
        json!([from_receipt.code, run["state"], run["stop"]["next"]]),
        json!([0, "stopped", "Legacy worker advice."]),
    )?;
    let stop = json!({
        "kind":"stop", "step":"write", "stoppedAt":"fixture stop",
        "next":"Use the latest journal advice.",
    });
    put_seed(
        &dir,
        "events.jsonl",
        &format!("{intent}\n{stop}\n"),
        Some(old + 2000),
    )?;
    let before = reader_homes(home, &w.home)?;
    let from_journal = read_caller(w, exe, home, &status, None)?;
    let stop = &from_journal.value["run"]["stop"];
    eq(
        w,
        "a legacy stop uses its newer journal when the receipt is stale",
        json!([from_journal.code, stop["stoppedAt"], stop["next"]]),
        json!([0, "fixture stop", "Use the latest journal advice."]),
    )?;
    unchanged(
        w,
        obs,
        "shortStatusLeavesLegacyJournalUnchanged",
        "short status leaves the legacy journal unchanged",
        reader_homes(home, &w.home)? == before,
    )
}

struct ReleaseFile {
    path: PathBuf,
    released: bool,
}

impl ReleaseFile {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            released: false,
        }
    }

    fn release(&mut self) -> io::Result<()> {
        fs::write(&self.path, "")?;
        self.released = true;
        Ok(())
    }
}

impl Drop for ReleaseFile {
    fn drop(&mut self) {
        if !self.released {
            let _ = fs::write(&self.path, "");
        }
    }
}

fn reader(w: &mut World, exe: &Path, args: &[&str]) -> io::Result<Reply> {
    let cwd = w.dir.clone();
    call(w, exe, &cwd, args, &[])
}

fn watch(w: &mut World, exe: &Path, id: &str, after: &str, json: bool) -> io::Result<Reply> {
    let mut args = vec![
        "wait",
        id,
        "--on",
        "stage",
        "--after",
        after,
        "--timeout-min",
        "0",
    ];
    if json {
        args.push("--json");
    }
    reader(w, exe, &args)
}

fn stage_rows(reply: &Reply) -> io::Result<Value> {
    columns(&reply.value["events"], &["kind", "stage", "previousStage"])
}

/// A JSON reply with its top-level printed-at stamp removed, so two reads compare by content.
fn unstamped_json(text: &str) -> Option<Value> {
    let mut value: Value = serde_json::from_str(text).ok()?;
    if let Some(object) = value.as_object_mut() {
        object.remove("printedAt");
    }
    Some(value)
}

fn short_status(
    w: &mut World,
    exe: &Path,
    id: &str,
    state: &str,
    stage: &str,
    outcome: &str,
) -> io::Result<()> {
    let text = reader(w, exe, &["status", id, "--short"])?;
    let snapshot = reader(w, exe, &["status", id, "--short", "--json"])?;
    let run = &snapshot.value["run"];
    eq(
        w,
        "short status reports the expected state and stage",
        json!([
            text.code,
            snapshot.code,
            snapshot.value["schemaVersion"],
            run["state"],
            run["stage"]
        ]),
        json!([0, 0, 1, state, stage]),
    )?;
    // Skip the printed-at stamp line ("at HH:MM …") that opens text views.
    let line = text
        .out
        .lines()
        .find(|line| !line.starts_with("at "))
        .unwrap_or("");
    let parts: Vec<_> = line.split("  ").collect();
    let state_column = if outcome.is_empty() {
        state.to_owned()
    } else {
        format!("{state} · {outcome}")
    };
    let age_ok = parts
        .iter()
        .rev()
        .nth(1)
        .and_then(|part| part.strip_suffix('s'))
        .and_then(|part| part.split_once('m'))
        .is_some_and(|(minutes, seconds)| {
            minutes.len() >= 2
                && seconds.len() == 2
                && minutes
                    .bytes()
                    .chain(seconds.bytes())
                    .all(|byte| byte.is_ascii_digit())
        });
    let sequence = format!("#{}", run["seq"]);
    check(
        w,
        "short text matches the snapshot's stage and journal sequence",
        line.starts_with(&format!("clamp  {id}  code-package  "))
            && parts.get(3) == Some(&state_column.as_str())
            && parts
                .get(4)
                .is_some_and(|part| part.starts_with(&format!("{stage} r1")))
            && age_ok
            && parts.last() == Some(&sequence.as_str()),
    )
}

fn live_state(f: &FlowWorld, dir: &Path) -> io::Result<Value> {
    Ok(json!([
        dirs(dir)?,
        fs::read_to_string(dir.join("events.jsonl"))?,
        claim(f)?,
        f.steps()?
    ]))
}

#[derive(PartialEq)]
struct FinishedState {
    journal: TreeState,
    claim: Value,
    steps: Vec<String>,
}

fn finished_state(f: &FlowWorld, dir: &Path) -> io::Result<FinishedState> {
    Ok(FinishedState {
        journal: tree(dir)?,
        claim: claim(f)?,
        steps: f.steps()?,
    })
}

fn detached(w: &mut World, f: &FlowWorld, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    patch(f, STUB, FIXED)?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let ready = f.codex.join("worker-ready");
    let mut release = ReleaseFile::new(f.codex.join("worker-release"));
    fs::write(f.codex.join("fake-worker-check-gate"), "")?;
    let shell_path = |path: &Path| -> io::Result<String> {
        let escaped = path_text(path)?.replace('\\', "/").replace('\'', "'\\''");
        Ok(format!("'{escaped}'"))
    };
    let gate = format!(
        "CODEX_HOME={} {} app-server --fixture-check-gate",
        shell_path(&f.codex)?,
        shell_path(&selected_codex_fixture(true)?)?,
    );
    let started = start(
        w,
        f,
        exe,
        "args-detach.json",
        json!({"verify":["node smoke.mjs", gate]}),
        true,
        &[],
    )?;
    eq(
        w,
        "the caller leaves after collecting the run ID",
        json!([started.code, started.value["status"]]),
        json!([0, "submitted"]),
    )?;
    let id = key(&started.value, "runId")?;
    let attached = reader(w, exe, &["code-package", "--resume", id])?;
    eq(
        w,
        "the second caller attaches to the same run",
        attached.value["runId"].clone(),
        json!(id),
    )?;
    let limit = Instant::now() + UNTIL;
    until(
        w,
        "the detached worker reached the held verification",
        limit,
        || ready.try_exists(),
    )?;
    let dir = journal(w, id);
    let before = live_state(f, &dir)?;
    let refused = reader(
        w,
        exe,
        &[
            "close",
            id,
            "--reason",
            "The reader tried to close a live run.",
        ],
    )?;
    check(
        w,
        "close refuses a live run and names its worker and the cancel command",
        refused.code == 1
            && refused
                .err
                .contains(&format!("pid {}", started.value["pid"]))
            && refused.err.contains("flow cancel"),
    )?;
    unchanged(
        w,
        obs,
        "refusingLiveCloseLeavesStateUnchanged",
        "refusing to close a live run leaves its journal, claim and model calls alone",
        live_state(f, &dir)? == before,
    )?;

    let first = watch(w, exe, id, "start", true)?;
    eq(
        w,
        "the stage wait can replay while a detached worker is still running",
        json!([
            first.code,
            first.value["schemaVersion"],
            first.value["status"]
        ]),
        json!([0, 1, "changed"]),
    )?;
    eq(
        w,
        "writer and checks are reported in order while verification is held",
        stage_rows(&first)?,
        json!([["stage", "writer", null], ["stage", "checks", "writer"]]),
    )?;
    let first_cursor = field(&first.value, "cursor")?;
    let text = watch(w, exe, id, "start", false)?;
    let text_cursor = text.out.trim_end().lines().last().unwrap_or("");
    eq(
        w,
        "text replay ends with the same cursor as JSON replay",
        json!([text.code, text_cursor]),
        json!([0, format!("cursor: {first_cursor}")]),
    )?;
    check(
        w,
        "text replay names the stage transition",
        text.out.contains("writer → checks r1"),
    )?;
    let caught_up = watch(
        w,
        exe,
        id,
        text_cursor.strip_prefix("cursor: ").unwrap_or(""),
        true,
    )?;
    eq(
        w,
        "the cursor from text continues the wait and stays unchanged at timeout",
        json!([caught_up.code, caught_up.value]),
        json!([3, {"schemaVersion":1, "status":"timeout", "events":[], "cursor":first_cursor}]),
    )?;
    let cursor = field(&caught_up.value, "cursor")?;
    let timeout = watch(w, exe, id, cursor, false)?;
    eq(
        w,
        "text timeout prints the timeout and cursor",
        json!([timeout.code, timeout.out]),
        json!([3, format!("timeout\ncursor: {cursor}\n")]),
    )?;
    short_status(w, exe, id, "running", "checks", "")?;
    startup_confirmation::confirms_submitted_worker_entry(w, exe, id)?;
    unchanged(
        w,
        obs,
        "stageWaitsLeaveHeldRunUnchanged",
        "stage waits leave the held journal, claim and model calls alone",
        live_state(f, &dir)? == before,
    )?;

    let remaining = limit
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    let cwd = w.dir.clone();
    let mut waiting = TimedCall::start(
        w,
        exe,
        &cwd,
        &["wait", id, "--timeout-min", "0.5"],
        &[],
        remaining,
    )?;
    let pending_until = Instant::now() + Duration::from_millis(250);
    let mut held = TimedCall::start(w, exe, &cwd, &["runs", "--active"], &[], remaining);
    let still_pending = (|| -> io::Result<bool> {
        let held = held
            .as_mut()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut pending = None;
        loop {
            let waiting_done = waiting.poll()?.is_some();
            let held_done = held.poll()?.is_some();
            if pending.is_none() && (waiting_done || Instant::now() >= pending_until) {
                pending = Some(!waiting_done);
            }
            if let Some(pending) = pending {
                if held_done {
                    return Ok(pending);
                }
            }
            thread::sleep(POLL);
        }
    })();
    let checked_while_held = (|| {
        let held = held?.finish(w)?;
        let pending = still_pending?;
        eq(w, "the detached worker is live and has its code-package label before verification is released",
            json!([held.code, columns(&held.value, &["runId", "label", "status"])?]),
            json!([0, [[id, "clamp", "running"]]]))?;
        unchanged(
            w,
            obs,
            "waitPendingWhileWorkerHeld",
            "wait stays pending while the worker is held",
            pending,
        )
    })();
    let released = release.release();
    let waited = waiting.finish(w);
    checked_while_held?;
    released?;
    let waited = waited?;
    eq(
        w,
        "wait returns when the detached worker finishes the same run",
        json!([
            waited.code,
            waited.value["runId"],
            waited.value["label"],
            waited.value["status"]
        ]),
        json!([0, id, "clamp", "finished"]),
    )?;
    let inspected = reader(w, exe, &["status", id])?;
    let final_result = if inspected.value["status"] == "finished" {
        &inspected.value["result"]
    } else {
        &Value::Null
    };
    let effects = json!([
        final_result["approved"],
        claim(f)?["status"],
        f.commits()?.len(),
        f.steps()?
    ]);
    observe(w, obs, "detachedRunEffects", effects.clone());
    eq(
        w,
        "detached execution, inspection and resume do not duplicate effects",
        effects,
        json!([true, "done", 1, ["write", "review 1"]]),
    )?;
    until(
        w,
        "the finished worker has published its final receipt",
        Instant::now() + UNTIL,
        || dir.join("worker-result.json").try_exists(),
    )?;
    let before_finished = finished_state(f, &dir)?;
    let handoff = reader(w, exe, &["status", id, "--handoff"])?;
    short_status(w, exe, id, "finished", "review", "approved")?;
    let handoff_text = reader(w, exe, &["status", id, "--handoff", "--text"])?;
    check(
        w,
        "the plain handoff is available separately",
        handoff_text.code == 0
            && handoff_text
                .out
                .starts_with(&format!("clamp  {id}  code-package  finished · approved")),
    )?;
    let status_again = reader(w, exe, &["status", id])?;
    let handoff_again = reader(w, exe, &["status", id, "--handoff"])?;
    check(
        w,
        "requesting the new forms preserves status and handoff JSON apart from the printed-at stamp",
        unstamped_json(&status_again.out) == unstamped_json(&inspected.out)
            && unstamped_json(&handoff_again.out) == unstamped_json(&handoff.out),
    )?;
    let last = reader(
        w,
        exe,
        &[
            "wait",
            "--all",
            "--on",
            "stage",
            "--after",
            first_cursor,
            "--timeout-min",
            "0",
            "--json",
        ],
    )?;
    eq(
        w,
        "a cursor still sees a detached run after its worker exits",
        json!([last.code, last.value["status"]]),
        json!([0, "changed"]),
    )?;
    eq(
        w,
        "review and finish both come back even when they were recorded between calls",
        stage_rows(&last)?,
        json!([["stage", "review", "checks"], ["finished", "review", null]]),
    )?;
    eq(
        w,
        "the finish carries the review verdict",
        last.value["events"][1]["outcome"].clone(),
        json!("approved"),
    )?;
    let events: Vec<_> = rows(&first.value["events"])?
        .iter()
        .chain(rows(&last.value["events"])?)
        .cloned()
        .collect();
    let recorded = FlowWorld::journal(&dir.join("events.jsonl"))?;
    let mut previous = 0;
    let sequences_match = events.iter().all(|event| {
        let Some(seq) = event["seq"].as_u64() else {
            return false;
        };
        let ordered = seq > previous;
        previous = seq;
        ordered
            && event["runId"] == id
            && event["label"] == "clamp"
            && event["workflow"] == "code-package"
            && recorded
                .iter()
                .any(|item| item["seq"] == seq && item["at"] == event["at"])
    });
    unchanged(
        w,
        obs,
        "stageSequencesAndTimesMatchJournal",
        "stage events have strictly increasing journal sequences and their recorded times",
        sequences_match,
    )?;
    let last_cursor = field(&last.value, "cursor")?;
    let full = watch(w, exe, id, "start", true)?;
    eq(
        w,
        "following the cursor delivers the same JSON events as an uninterrupted JSON replay",
        json!([full.code, full.value]),
        json!([0, {"schemaVersion":1, "status":"changed", "events":events, "cursor":last_cursor}]),
    )?;
    let complete = watch(w, exe, id, last_cursor, false)?;
    check(
        w,
        "a delivered finish ends later waits",
        complete.code == 1 && complete.err.contains("All selected runs have finished"),
    )?;
    let damaged = watch(w, exe, id, &format!("{last_cursor}."), false)?;
    check(
        w,
        "a damaged cursor is a wrong call",
        damaged.code == 1 && damaged.err.contains("Invalid stage cursor"),
    )?;
    unchanged(
        w,
        obs,
        "replayingFinishedRunLeavesStateUnchanged",
        "replaying the finished run leaves its journal unchanged",
        finished_state(f, &dir)? == before_finished,
    )?;
    for command in ["close", "cancel"] {
        let ended = reader(w, exe, &[command, id, "--reason", "Already reviewed."])?;
        check(
            w,
            &format!("{command} refuses a finished run"),
            ended.code == 1 && ended.err.contains(&format!("run {id} has finished")),
        )?;
    }
    unchanged(
        w,
        obs,
        "finishedRefusalsLeaveStateUnchanged",
        "both refusals leave the finished run unchanged",
        finished_state(f, &dir)? == before_finished,
    )
}

fn hold_writer(f: &FlowWorld) -> io::Result<ReleaseFile> {
    let marker = "release-held-writer";
    put_json(
        &f.codex.join("fake-flow-transport.json"),
        &json!({"holdCompletion": {"step": "write", "marker": marker}}),
    )?;
    Ok(ReleaseFile::new(f.codex.join(marker)))
}

fn complete_events(dir: &Path) -> io::Result<Vec<Value>> {
    let text = fs::read_to_string(dir.join("events.jsonl"))?;
    let complete = text.rsplit_once('\n').map_or("", |(complete, _)| complete);
    complete
        .split('\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

#[cfg(unix)]
fn worker_exited(pid: u32) -> io::Result<bool> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let pid = i32::try_from(pid).map_err(io::Error::other)?;
    if pid <= 0 {
        return Err(io::Error::other("invalid worker PID"));
    }
    // Signal zero checks the recorded worker without signalling it.
    if unsafe { kill(pid, 0) } != 0 {
        return match io::Error::last_os_error() {
            error if error.raw_os_error() == Some(3) => Ok(true), // ESRCH
            error => Err(error),
        };
    }
    #[cfg(target_os = "linux")]
    {
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => return Err(error),
        };
        Ok(stat
            .rsplit_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with("Z ")))
    }
    #[cfg(not(target_os = "linux"))]
    Ok(false)
}

#[cfg(windows)]
fn worker_exited(pid: u32) -> io::Result<bool> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    if pid == 0 {
        return Err(io::Error::other("invalid worker PID"));
    }
    // A synchronize-only handle can detect a terminated worker even if a
    // different process still has the exited worker's handle open.
    let handle = unsafe { OpenProcess(0x00100000, 0, pid) };
    if handle.is_null() {
        return match io::Error::last_os_error() {
            error if error.raw_os_error() == Some(87) => Ok(true), // ERROR_INVALID_PARAMETER
            error => Err(error),
        };
    }
    let result = match unsafe { WaitForSingleObject(handle, 0) } {
        0 => Ok(true),
        258 => Ok(false),
        _ => Err(io::Error::last_os_error()),
    };
    unsafe { CloseHandle(handle) };
    result
}

fn cancel_review(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    git(&f.repo, &["config", "core.autocrlf", "false"])?;
    patch(&f, STUB, FIXED)?;
    f.answer("review 1", &json!({"flowHang":true}))?;
    // Dropping the marker guard also lets the held review exit on an early error.
    let marker = "release-held-review";
    let _release = ReleaseFile::new(f.codex.join(marker));
    put_json(
        &f.codex.join("fake-flow-transport.json"),
        &json!({"disconnectOnRelease": {"step": "review 1", "marker": marker}}),
    )?;
    let started = start(
        w,
        &f,
        exe,
        "args-isolated.json",
        json!({"isolated":true}),
        true,
        &[],
    )?;
    eq(
        w,
        "the review can run detached",
        json!([started.code, started.value["status"]]),
        json!([0, "submitted"]),
    )?;
    let id = key(&started.value, "runId")?;
    let dir = journal(w, id);
    until(
        w,
        "the held review turn started and its submission was recorded",
        Instant::now() + UNTIL,
        || {
            Ok(f.steps()?.iter().any(|step| step == "review 1")
                && complete_events(&dir)?
                    .iter()
                    .any(|event| event["kind"] == "submitted" && event["step"] == "review 1"))
        },
    )?;
    let candidate_ref = format!("refs/zodchi/candidates/{id}/1");
    let candidate = git(&f.repo, &["rev-parse", &candidate_ref])?;
    observe(
        w,
        obs,
        "candidateBeforeCancellation",
        json!({"ref":candidate_ref, "head":candidate}),
    );
    check(
        w,
        "the isolated review has a retained candidate before cancellation",
        candidate.len() == 40
            && candidate
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let cwd = w.dir.clone();
    let reason = "The owner withdrew the review.";
    let cancel_args = ["cancel", id, "--reason", reason];
    let requested = timed(
        w,
        exe,
        &cwd,
        &cancel_args,
        &[("ZODCHI_FLOW_CUT", "flow cancel request")],
        SHORT,
    )?;
    let request = read_json(&dir.join("shutdown-request.json"))?;
    let pending = json!([
        requested.code,
        request["kind"],
        request["pid"],
        request["reason"],
        claim(&f)?["status"]
    ]);
    observe(w, obs, "durableCancellationRequest", pending.clone());
    eq(
        w,
        "the cancellation event is durable before the worker is signalled",
        pending,
        json!([75, "cancel requested", started.value["pid"], reason, "open"]),
    )?;
    let live = timed(w, exe, &cwd, &["status", id], &[], SHORT)?;
    eq(
        w,
        "a cut before signalling leaves the worker live",
        live.value["status"].clone(),
        json!("running"),
    )?;
    let cancel_started = Instant::now();
    let cancelled = timed(w, exe, &cwd, &cancel_args, &[], Duration::from_secs(65))?;
    let timely = cancel_started.elapsed() < Duration::from_secs(60);
    eq(
        w,
        "cancel reports the in-flight review as an unknown outcome",
        json!([
            cancelled.code,
            cancelled.value["verdict"],
            cancelled.value["reason"],
            cancelled.value["stoppedAt"],
            cancelled.value["unknownOutcome"]
        ]),
        json!([0, "closed", reason, "review 1", "review 1"]),
    )?;
    unchanged(
        w,
        obs,
        "cancelCompletesWithinWorkerWaitLimit",
        "cancel completes within the worker wait limit",
        timely,
    )?;
    let pid = started.value["pid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| io::Error::other("missing worker PID"))?;
    let exited = worker_exited(pid)?;
    let lock = dir.join("lock").try_exists()?;
    observe(
        w,
        obs,
        "cancelledWorkerState",
        json!({"exited":exited, "lockExists":lock}),
    );
    check(
        w,
        "cancel waits for the worker to exit and releases its lock",
        exited && !lock,
    )?;
    let saved = read_json(&dir.join("result.json"))?;
    let claim_status = claim(&f)?["status"].clone();
    observe(
        w,
        obs,
        "cancelledResultAndClaim",
        json!([saved, claim_status]),
    );
    eq(
        w,
        "cancel closes the claim and saves the returned result",
        json!([claim_status, saved]),
        json!(["closed", cancelled.value]),
    )?;
    let history = complete_events(&dir)?;
    let request_event = event(&history, "cancel requested")?;
    let closed_event = event(&history, "closed")?;
    check(
        w,
        "the cancellation request identifies the worker before the closing event",
        request_event["reason"] == reason
            && request_event["pid"] == started.value["pid"]
            && request_event["requestedAt"] == request["at"]
            && request_event["seq"]
                .as_u64()
                .zip(closed_event["seq"].as_u64())
                .is_some_and(|(a, b)| a < b),
    )?;
    let resumed = timed(
        w,
        exe,
        &cwd,
        &["code-package", "--resume", id, "--detach"],
        &[],
        SHORT,
    )?;
    let steps = f.steps()?;
    observe(w, obs, "stepsAfterCancelledResume", json!(steps));
    eq(
        w,
        "resume returns the saved unknown outcome without retrying the review",
        json!([resumed.code, resumed.value, steps]),
        json!([2, cancelled.value, ["write", "review 1"]]),
    )?;
    let retry = timed(
        w,
        exe,
        &cwd,
        &["code-package", "--resume", id, "--rerun", "review 1"],
        &[],
        SHORT,
    )?;
    let steps = f.steps()?;
    observe(w, obs, "stepsAfterCancelledRerun", json!(steps));
    eq(
        w,
        "an explicit rerun cannot repeat a closed review",
        json!([retry.code, steps]),
        json!([1, ["write", "review 1"]]),
    )?;
    let applied = timed(w, exe, &cwd, &["apply", id], &[], SHORT)?;
    let retained = json!([git(&f.repo, &["rev-parse", &candidate_ref])?, f.commits()?]);
    observe(w, obs, "candidateAfterBlockedApply", retained.clone());
    eq(
        w,
        "a cancelled isolated candidate stays available and cannot be applied",
        json!([applied.code, applied.value["status"], retained]),
        json!([2, "blocked", [candidate, []]]),
    )?;
    eq(
        w,
        "cancel records the retained candidate even without a saved result",
        cancelled.value["candidate"]["ref"].clone(),
        json!(candidate_ref),
    )
}

fn event<'a>(events: &'a [Value], kind: &str) -> io::Result<&'a Value> {
    events
        .iter()
        .find(|event| event["kind"] == kind)
        .ok_or_else(|| io::Error::other(format!("missing {kind} event")))
}

fn pending_remarks(value: &Value) -> io::Result<Value> {
    columns(&value["pendingRemarks"], &["remarkId", "text"])
}

fn remark_during_write(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    fail_review: bool,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    patch(&f, STUB, FIXED)?;
    let review = FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]);
    let first_review = if fail_review {
        json!({"flowError":{"message":"Fixture review failed."}})
    } else {
        review.clone()
    };
    f.answer("review 1", &first_review)?;
    f.answer(
        "close 1",
        &FlowWorld::patch(
            vec![f.modify_from(MATH, FIXED, &format!("// Keep values in range.\n{FIXED}"))?],
            "clamp keeps x in range",
        ),
    )?;
    f.answer("review 2", &FlowWorld::review("approved", vec![]))?;
    let mut release = hold_writer(&f)?;
    let started = start(
        w,
        &f,
        exe,
        "args-two-rounds.json",
        json!({"rounds":2}),
        true,
        &[],
    )?;
    eq(
        w,
        "the fake writer runs in the detached worker",
        json!([started.code, started.value["status"]]),
        json!([0, "submitted"]),
    )?;
    let id = key(&started.value, "runId")?;
    until(
        w,
        "the fake writer has started its held turn",
        Instant::now() + UNTIL,
        || Ok(f.steps()?.iter().any(|step| step == "write")),
    )?;
    let message = "Check the upper bound before approving.";
    let file = w.dir.join("remark.txt");
    fs::write(&file, message)?;
    let owner = |w: &mut World, args: &[&str]| call(w, exe, &f.repo, args, &[]);
    let remark = owner(w, &["remark", id, "--file", path_text(&file)?])?;
    eq(
        w,
        "remark explains that delivery follows the active writer turn",
        json!([remark.code, remark.value["step"], remark.value["afterStep"]]),
        json!([0, "next model step", "write"]),
    )?;
    let remark_id = key(&remark.value, "remarkId")?;
    let status = owner(w, &["status", id])?;
    eq(
        w,
        "status lists the remark while the writer is still running",
        json!([
            status.code,
            status.value["status"],
            pending_remarks(&status.value)?
        ]),
        json!([0, "running", [[remark_id, message]]]),
    )?;
    release.release()?;
    let waited = owner(w, &["wait", id, "--timeout-min", "0.5"])?;
    if fail_review {
        eq(
            w,
            "the failed review leaves a resumable stop",
            json!([waited.code, waited.value["status"]]),
            json!([2, "stopped"]),
        )?;
        let stopped = owner(w, &["status", id])?;
        eq(
            w,
            "status keeps the remark pending after the gateway failure",
            json!([
                stopped.code,
                stopped.value["stoppedAt"],
                pending_remarks(&stopped.value)?
            ]),
            json!([0, "gateway failed at review 1", [[remark_id, message]]]),
        )?;
        f.answer("review 1", &review)?;
        let rerun = owner(w, &["code-package", "--resume", id, "--rerun", "review 1"])?;
        eq(
            w,
            "the rerun completes the package",
            json!([rerun.code, rerun.value["approved"]]),
            json!([0, true]),
        )?;
    } else {
        eq(
            w,
            "the package completes after the fake writer is released",
            json!([waited.code, waited.value["status"]]),
            json!([0, "finished"]),
        )?;
    }
    let turns = FlowWorld::journal(&w.codex.join("fake-turns.jsonl"))?;
    let deliveries = turns
        .iter()
        .map(|turn| {
            Ok(json!([
                field(turn, "step")?,
                field(turn, "prompt")?.matches(message).count()
            ]))
        })
        .collect::<io::Result<Vec<_>>>()?;
    observe(w, obs, "remarkDeliveriesByTurn", json!(deliveries));
    let expected = if fail_review {
        json!([
            ["write", 0],
            ["review 1", 1],
            ["review 1", 1],
            ["close 1", 0],
            ["review 2", 0]
        ])
    } else {
        json!([
            ["write", 0],
            ["review 1", 1],
            ["close 1", 0],
            ["review 2", 0]
        ])
    };
    eq(
        w,
        if fail_review {
            "the failed review and its rerun each receive the remark once"
        } else {
            "exactly the next model step receives the remark once"
        },
        json!(deliveries),
        expected,
    )?;
    let status = owner(w, &["status", id])?;
    let remarks = &status.value["pendingRemarks"];
    eq(
        w,
        "status clears the delivered remark",
        if remarks.is_null() {
            json!([])
        } else {
            remarks.clone()
        },
        json!([]),
    )
}

fn close_file_intent(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    cut: &str,
    step: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    patch(&f, STUB, FIXED)?;
    let interrupted = start(
        w,
        &f,
        exe,
        "args-cut.json",
        json!({}),
        false,
        &[("ZODCHI_FLOW_CUT", cut)],
    )?;
    check(
        w,
        &format!("the worker was cut at {cut}"),
        interrupted.code == 75,
    )?;
    let runs = dirs(&w.zhome.join("flows"))?;
    let id = runs
        .first()
        .ok_or_else(|| io::Error::other("missing interrupted run"))?;
    let closed = call(
        w,
        exe,
        &f.repo,
        &[
            "close",
            id,
            "--reason",
            "The owner ended the interrupted run.",
        ],
        &[],
    )?;
    eq(
        w,
        &format!("close reports the step and paths with an unsettled {cut} intent"),
        json!([
            closed.code,
            closed.value["verdict"],
            closed.value["unknownOutcome"],
            closed.value["unknownOutcomeFiles"]
        ]),
        json!([0, "closed", step, [MATH]]),
    )?;
    let effects = json!([f.commits()?, f.steps()?, claim(&f)?["status"]]);
    observe(w, obs, "interruptedCloseEffects", effects.clone());
    eq(
        w,
        "closing leaves the file effects as recorded and makes no new call",
        effects,
        json!([[], ["write"], "closed"]),
    )
}

pub fn flow_worker_reattach(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-worker-reattach";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        journal_readers(w, &f, exe, obs)?;
        detached(w, &f, exe, obs)?;
        with_fixture(w, "flow-worker-cancel", |w| cancel_review(w, exe, obs))?;
        with_fixture(w, "flow-worker-live-remark", |w| {
            remark_during_write(w, exe, obs, false)
        })?;
        with_fixture(w, "flow-worker-remark-rerun", |w| {
            remark_during_write(w, exe, obs, true)
        })?;
        with_fixture(w, "flow-worker-close-apply-write", |w| {
            close_file_intent(w, exe, obs, "apply write", "apply write")
        })?;
        with_fixture(w, "flow-worker-close-index-1", |w| {
            close_file_intent(w, exe, obs, "index 1", "commit 1")
        })
    })
}

pub fn flow_owner_reply(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-owner-reply";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        let run = reply_to_question(w, &f, exe, obs)?;
        close_waiting_run(w, &f, exe, obs, &run)?;
        with_fixture(w, "flow-owner-reply-foreground", |w| {
            resume_waiting_worker_in_foreground(w, exe, obs)
        })
    })
}

const PRIVATE_WORD: &str = "SampleSensitiveName";

fn reply_to_question(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    obs: &mut Observations,
) -> io::Result<String> {
    f.answer("write", &blocked("Which boundary applies?"))?;
    let first = start(w, f, exe, "args-owner-question.json", json!({}), false, &[])?;
    let id = key(&first.value, "runId")?;
    let open = claim(f)?["status"].clone();
    observe(w, obs, "claimWaitingForAnswer", open.clone());
    eq(
        w,
        "the decision preserves the run and claim",
        json!([first.code, first.value["status"], open]),
        json!([2, "waiting", "open"]),
    )?;
    let inspected = reader(w, exe, &["status", id])?;
    eq(
        w,
        "the second caller can see the decision",
        inspected.value["status"].clone(),
        json!("waiting"),
    )?;
    let cwd = w.dir.clone();
    let waited = timed(w, exe, &cwd, &["wait", id], &[], SHORT)?;
    eq(
        w,
        "wait immediately returns the owner's free-form question",
        json!([
            waited.code,
            waited.value["runId"],
            waited.value["status"],
            waited.value["waiting"],
            waited.value["question"]
        ]),
        json!([2, id, "waiting", "question", inspected.value["question"]]),
    )?;
    reader(w, exe, &["code-package", "--resume", id])?;
    let steps = f.steps()?;
    observe(w, obs, "stepsBeforeOwnerAnswer", json!(steps));
    eq(
        w,
        "resume before an answer spends no second turn",
        json!(steps),
        json!(["write"]),
    )?;

    let input = w.dir.join("input.txt");
    let input_arg = path_text(&input)?;
    fs::write(
        w.zhome.join("private-words.txt"),
        format!("{PRIVATE_WORD}\n"),
    )?;
    let payload = "LOCAL_FIXTURE_VALUE";
    let boundary = |tag| format!("-----{tag} TEST PRIVATE KEY-----");
    fs::write(
        &input,
        format!(
            "Keep the output integer.\n{PRIVATE_WORD}\n{}\n{payload}\n{}",
            boundary("BEGIN"),
            boundary("END")
        ),
    )?;
    let remark = reader(w, exe, &["remark", id, "--file", input_arg])?;
    eq(
        w,
        "the steering remark is accepted",
        json!([remark.code, remark.value["status"]]),
        json!([0, "recorded"]),
    )?;
    let remark_id = key(&remark.value, "remarkId")?;
    let dir = journal(w, id);
    let persisted = fs::read_to_string(dir.join("remarks").join(format!("{remark_id}.json")))?;
    observe(w, obs, "persistedOwnerRemark", json!(persisted));
    check(
        w,
        "a multiline private key shaped block is scrubbed before persistence",
        !persisted.contains(payload),
    )?;

    fs::write(&input, "Use the limits from the brief.")?;
    let reply = reader(w, exe, &["reply", id, "--file", input_arg])?;
    eq(
        w,
        "the owner explicitly answers",
        json!([reply.code, reply.value["status"]]),
        json!([0, "ready"]),
    )?;
    patch(f, STUB, FIXED)?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let result = reader(w, exe, &["code-package", "--resume", id])?;
    let effects = json!([claim(f)?["status"], f.steps()?]);
    observe(w, obs, "ownerReplyEffects", effects.clone());
    eq(
        w,
        "the explicit continuation finishes under the original run ID",
        json!([
            result.code,
            result.value["runId"],
            result.value["verdict"],
            effects[0],
            effects[1]
        ]),
        json!([0, id, "approved", "done", ["write", "write", "review 1"]]),
    )?;
    let next = fs::read_to_string(
        dir.join("requests")
            .join(format!("flow-{id}-write-a2.json")),
    )?;
    let output_constraint = next.contains("Keep the output integer.");
    let reply_constraint = next.contains("Use the limits from the brief.");
    let redacted = next.contains("[private text removed]");
    let private_word_present = next.contains(PRIVATE_WORD);
    observe(
        w,
        obs,
        "resumedWriterPrompt",
        json!({
            "hasRemark":output_constraint, "hasReply":reply_constraint,
            "hasRedaction":redacted, "hasPrivateWord":private_word_present
        }),
    );
    check(
        w,
        "the next prompt includes only scrubbed owner input",
        output_constraint && reply_constraint && redacted && !private_word_present,
    )?;
    Ok(id.to_owned())
}

fn close_waiting_run(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    obs: &mut Observations,
    earlier_id: &str,
) -> io::Result<()> {
    git(&f.repo, &["config", "core.autocrlf", "false"])?;
    patch(f, FIXED, &format!("// Keep the clamp in range.\n{FIXED}"))?;
    f.answer(
        "review 1",
        &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
    )?;
    f.answer("close 1", &blocked("Should the comment name the limits?"))?;
    let waiting = start(
        w,
        f,
        exe,
        "args-owner-close.json",
        json!({"isolated":true, "rounds":2}),
        false,
        &[],
    )?;
    let id = key(&waiting.value, "runId")?;
    let open = claim(f)?["status"].clone();
    observe(w, obs, "claimWaitingWithOpenFinding", open.clone());
    eq(
        w,
        "the second run waits for the owner with an open review finding",
        json!([
            waiting.code,
            waiting.value["status"],
            open,
            waiting.value["openFindings"].as_array().map(Vec::len)
        ]),
        json!([2, "waiting", "open", 1]),
    )?;
    let dir = journal(w, id);
    let earlier_dir = journal(w, earlier_id);
    let earlier = tree(&earlier_dir)?;
    let before = finished_state(f, &dir)?;
    let oversized = "x".repeat(501);
    for args in [
        &["close", id][..],
        &["cancel", id],
        &["close", id, "--reason", &oversized],
    ] {
        let invalid = reader(w, exe, args)?;
        check(
            w,
            &format!("{} rejects a missing or oversized reason", args[0]),
            invalid.code == 1,
        )?;
    }
    unchanged(
        w,
        obs,
        "invalidReasonsLeaveWaitingRunUnchanged",
        "invalid reasons leave the waiting run unchanged",
        finished_state(f, &dir)? == before,
    )?;
    fs::create_dir_all(dir.join("tmp"))?;
    let raw_reason = format!("The owner deferred the change.\n{PRIVATE_WORD}");
    let screened_reason = "The owner deferred the change.\n[private text removed]";
    let closed = reader(w, exe, &["close", id, "--reason", &raw_reason])?;
    let saved = read_json(&dir.join("result.json"))?;
    let claim_status = claim(f)?["status"].clone();
    observe(
        w,
        obs,
        "ownerClosedResultAndClaim",
        json!([saved, claim_status]),
    );
    eq(w, "close preserves the stopped step and open findings and closes the claim with the screened reason",
        json!([closed.code, closed.value, saved["verdict"], saved["reason"], saved["stoppedAt"], saved["openFindings"], claim_status]),
        json!([0, saved, "closed", screened_reason, "close 1", waiting.value["openFindings"], "closed"]))?;
    eq(
        w,
        "close recovers the newest retained candidate from its ref",
        saved["candidate"].clone(),
        waiting.value["candidate"].clone(),
    )?;
    let events_text = fs::read_to_string(dir.join("events.jsonl"))?;
    let history = events_text
        .trim_end()
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    let closing = event(&history, "closed")?;
    let has_time = closing["at"].as_str().and_then(utc_ms).is_some();
    let has_private = events_text.contains(PRIVATE_WORD);
    observe(
        w,
        obs,
        "ownerClosedEvent",
        json!({
            "reason":closing["reason"], "hasTimestamp":has_time, "hasPrivateWord":has_private
        }),
    );
    check(
        w,
        "the closed event has a timestamp and records only screened text",
        !has_private && closing["reason"] == screened_reason && has_time,
    )?;
    unchanged(
        w,
        obs,
        "closeRemovesTemporaryDirectory",
        "close runs the normal post-run cleanup",
        !dir.join("tmp").try_exists()?,
    )?;
    let status = reader(w, exe, &["status", id])?;
    let runs = reader(w, exe, &["runs"])?;
    let listed = row(&runs.value, id)?;
    eq(
        w,
        "status and runs show the closed run",
        json!([
            status.code,
            status.value["status"],
            status.value["event"],
            status.value["result"],
            runs.code,
            listed["status"],
            listed["live"]
        ]),
        json!([0, "closed", "closed", saved, 0, "closed", false]),
    )?;
    let restored = reader(w, exe, &["code-package", "--resume", id])?;
    let steps = f.steps()?;
    let earlier_unchanged = tree(&earlier_dir)? == earlier;
    observe(
        w,
        obs,
        "ownerCloseResumeEffects",
        json!([steps, earlier_unchanged]),
    );
    eq(
        w,
        "resume prints the saved owner close without a model call or touching the earlier run",
        json!([restored.code, restored.value, steps, earlier_unchanged]),
        json!([0, saved, before.steps, true]),
    )?;
    let after = finished_state(f, &dir)?;
    let repeated = reader(w, exe, &["close", id, "--reason", "A second reason."])?;
    check(
        w,
        "an explicitly closed run is finished",
        repeated.code == 1 && repeated.err.contains(&format!("run {id} has finished")),
    )?;
    unchanged(
        w,
        obs,
        "repeatedCloseLeavesSavedReasonUnchanged",
        "a repeated close cannot replace the saved reason",
        finished_state(f, &dir)? == after,
    )?;

    let claim_event = history
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "claim")
        .ok_or_else(|| io::Error::other("missing claim event"))?;
    close_stored_claim(w, f, exe, obs, &dir, claim_event, &after)
}

fn close_stored_claim(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    obs: &mut Observations,
    waiting_dir: &Path,
    claim_event: &Value,
    original: &FinishedState,
) -> io::Result<()> {
    // The stored label contract accepts 60 characters, while fresh runs cap labels at 40.
    let id = "stored-code-package";
    let label = format!("stored-{}", "x".repeat(53));
    let dir = journal(w, id);
    let run_file = dir.join("run.json");
    let mut run = read_json(&waiting_dir.join("run.json"))?;
    run["runId"] = json!(id);
    run["inputs"]["args"]["label"] = json!(format!("../{label}"));
    let claim_file = Path::new(field(&claim_event["result"], "file")?);
    let claim_dir = fs::canonicalize(
        claim_file
            .parent()
            .ok_or_else(|| io::Error::other("missing claim directory"))?,
    )?;
    if !claim_dir.starts_with(fs::canonicalize(w.home.join(".zodchi/packages"))?) {
        return Err(io::Error::other("claim path outside fixture packages"));
    }
    let stored_claim = claim_dir.join(format!("{label}.json"));
    let mut seed_claim = claim(f)?;
    let fields = seed_claim
        .as_object_mut()
        .ok_or_else(|| io::Error::other("missing claim object"))?;
    fields.insert("label".into(), json!(label));
    fields.insert("run".into(), json!(id));
    fields.insert("status".into(), json!("open"));
    fields.shift_remove("closedAt");
    put_json(&stored_claim, &seed_claim)?;
    fs::create_dir(&dir)?;
    put_json(&run_file, &run)?;
    fs::write(
        dir.join("events.jsonl"),
        format!("{}\n", json!({"kind":"waiting", "step":"write"})),
    )?;

    let reason = "Stop the stored run.";
    let before_invalid = tree(&dir)?;
    let invalid = reader(w, exe, &["cancel", id, "--reason", reason])?;
    check(
        w,
        "cancel rejects an unsafe stored label",
        invalid.code == 1 && invalid.err.contains("no valid package label"),
    )?;
    unchanged(
        w,
        obs,
        "invalidStoredClaimLeavesJournalUnchanged",
        "an invalid claim identity leaves the run without a shutdown request",
        tree(&dir)? == before_invalid,
    )?;

    run["inputs"]["args"]["label"] = json!(label);
    put_json(&run_file, &run)?;
    let closed = reader(w, exe, &["close", id, "--reason", reason])?;
    let own = read_json(&stored_claim)?;
    let other = claim(f)?;
    observe(w, obs, "claimsAfterStoredClose", json!([own, other]));
    eq(
        w,
        "close releases the stored long-label claim and leaves the other claim alone",
        json!([
            closed.code,
            closed.value["verdict"],
            own["run"],
            own["status"],
            other
        ]),
        json!([0, "closed", id, "closed", original.claim]),
    )?;
    let restored = reader(w, exe, &["code-package", "--resume", id])?;
    let steps = f.steps()?;
    observe(w, obs, "stepsAfterStoredResume", json!(steps));
    eq(
        w,
        "resume returns the stored long-label result without a model call",
        json!([restored.code, restored.value, steps]),
        json!([0, closed.value, original.steps]),
    )
}

fn resume_waiting_worker_in_foreground(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let question = "Initial detached question?";
    f.answer("write", &blocked(question))?;
    let detached = start(w, &f, exe, "args.json", json!({}), true, &[])?;
    let id = key(&detached.value, "runId")?;
    let dir = journal(w, id);
    let receipt = dir.join("worker-result.json");
    until(
        w,
        "the detached writer has recorded its waiting receipt",
        Instant::now() + UNTIL,
        || receipt.try_exists(),
    )?;
    let deadline = Instant::now() + UNTIL;
    loop {
        let live = call(w, exe, &f.repo, &["runs", "--live"], &[])?;
        let exited = live.code == 0 && rows(&live.value)?.iter().all(|row| row["runId"] != id);
        if exited || Instant::now() >= deadline {
            check(w, "the detached writer has exited", exited)?;
            break;
        }
        thread::sleep(POLL);
    }
    let waiting_advice = read_json(&receipt)?;
    observe(w, obs, "detachedWaitingReceipt", waiting_advice.clone());
    eq(
        w,
        "the receipt contains the detached writer's question",
        json!([waiting_advice["status"], waiting_advice["question"]]),
        json!(["waiting", question]),
    )?;
    let answer = w.dir.join("answer.txt");
    fs::write(&answer, "Continue with the requested scope.\n")?;
    let reply = call(
        w,
        exe,
        &f.repo,
        &["reply", id, "--file", path_text(&answer)?],
        &[],
    )?;
    check(w, "the owner answers the detached writer", reply.code == 0)?;

    f.answer(
        "write",
        &json!({"flowError":{"message":"Foreground writer failed."}}),
    )?;
    let mut release = hold_writer(&f)?;
    let foreground = TimedCall::start(
        w,
        exe,
        &f.repo,
        &["code-package", "--resume", id],
        &[],
        Duration::from_secs(120),
    )?;
    let checked_while_held = (|| {
        until(
            w,
            "the resumed writer has started its held turn",
            Instant::now() + UNTIL,
            || Ok(f.steps()?.len() == 2),
        )?;
        unchanged(
            w,
            obs,
            "waitingReceiptWhileForegroundWriterIsLive",
            "the earlier waiting receipt is still on disk while the foreground writer is live",
            read_json(&receipt)? == waiting_advice,
        )?;
        let live = call(w, exe, &f.repo, &["status", id], &[])?;
        eq(
            w,
            "plain status reports the live foreground resume as running",
            json!([live.code, live.value["status"]]),
            json!([0, "running"]),
        )?;
        check(
            w,
            "plain status omits the earlier waiting receipt during the resume",
            live.value.get("lastResult").is_none(),
        )
    })();
    let released = release.release();
    let failure = foreground.finish(w);
    checked_while_held?;
    released?;
    let failure = failure?;
    check(
        w,
        "the foreground resume stops the writer",
        failure.code == 2,
    )?;
    unchanged(
        w,
        obs,
        "waitingReceiptAfterForegroundStop",
        "the detached receipt remains on disk after foreground resume",
        read_json(&receipt)? == waiting_advice,
    )?;

    let before = tree(&dir)?;
    let short = call(w, exe, &f.repo, &["status", id, "--short", "--json"], &[])?;
    let run = &short.value["run"];
    eq(
        w,
        "short status uses the foreground stop and omits the detached worker's obsolete advice",
        json!([
            short.code,
            run["state"],
            run["stop"]["stoppedAt"],
            run["stop"]["next"]
        ]),
        json!([0, "stopped", failure.value["stoppedAt"], null]),
    )?;
    let plain = call(w, exe, &f.repo, &["status", id], &[])?;
    check(
        w,
        "plain status also omits the old worker result",
        plain.code == 0
            && plain.value["event"] == "stop"
            && plain.value.get("lastResult").is_none(),
    )?;
    let attention = call(w, exe, &f.repo, &["attention"], &[])?;
    let current = row(&attention.value, id)?;
    check(
        w,
        "attention reports the foreground stop without the previous question",
        current["kind"] == "stopped"
            && current["cause"]
                .as_str()
                .is_some_and(|cause| !cause.contains(question)),
    )?;
    unchanged(
        w,
        obs,
        "foregroundStopReadersLeaveJournalUnchanged",
        "readers leave the resumed run's journal unchanged",
        tree(&dir)? == before,
    )
}
