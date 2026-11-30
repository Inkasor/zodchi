//! Release-only end-to-end probe for the shipped release-acceptance command.

use serde_json::{json, Value};
use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::video_media as media;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const USAGE: &str = "Usage: zodchi-e2e-chromium-release --cli <file> --repo <dir> --head <full-sha> --chromium <file> --playwright <index.js> --out <new-dir>";
const SDK_VERSION: &str = "1.65.1";
const SCENARIO: &str = "chromium";
const FRAME: &str = "render-after.png";
const DIAGNOSTIC: &str = "browser-tool-diagnostic.json";
const DIAGNOSTIC_LIMIT: u64 = 16 * 1024;

struct Inputs {
    cli: PathBuf,
    repo: PathBuf,
    head: String,
    chromium: PathBuf,
    module: PathBuf,
    out: PathBuf,
}

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.to_owned().into())
    }
}

fn inputs() -> Result<Inputs> {
    let mut values = std::collections::BTreeMap::new();
    let mut args = env::args().skip(1);
    while let Some(flag) = args.next() {
        require(
            matches!(
                flag.as_str(),
                "--cli" | "--repo" | "--head" | "--chromium" | "--playwright" | "--out"
            ),
            USAGE,
        )?;
        let value = args.next().ok_or(USAGE)?;
        require(
            !value.is_empty() && values.insert(flag, value).is_none(),
            USAGE,
        )?;
    }
    let get = |flag: &str| values.get(flag).cloned().ok_or(USAGE);
    let head = get("--head")?;
    require(
        matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "--head must be a full Git commit SHA",
    )?;
    Ok(Inputs {
        cli: get("--cli")?.into(),
        repo: get("--repo")?.into(),
        head: head.to_ascii_lowercase(),
        chromium: get("--chromium")?.into(),
        module: get("--playwright")?.into(),
        out: env::current_dir()?.join(get("--out")?),
    })
}

fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    fs::write(path, serde_json::to_vec_pretty(value)?)?;
    Ok(())
}

fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn stamp(path: &Path) -> Result<Value> {
    Ok(media::pin(path)?)
}

fn file(path: &Path, name: &str) -> Result<PathBuf> {
    let real =
        fs::canonicalize(path).map_err(|error| format!("{name} {}: {error}", path.display()))?;
    require(real.is_file(), &format!("{name} must be a regular file"))?;
    Ok(real)
}

fn sdk_entry(dir: &Path, name: &str) -> Result<Value> {
    let manifest = read_json(&dir.join("package.json"))?;
    require(
        manifest["name"] == name && manifest["version"] == SDK_VERSION,
        &format!("Use {name} {SDK_VERSION} from the release fixture lockfile"),
    )?;
    stamp(&file(&dir.join("index.js"), name)?)
}

struct Fixture {
    origin: String,
    stop: mpsc::Sender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn start(head: &str) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let origin = format!("http://{}", listener.local_addr()?);
        let health = json!({ "release": { "commit": head } }).to_string();
        let (stop, stopped) = mpsc::channel();
        let thread = thread::spawn(move || loop {
            if stopped.try_recv().is_ok() {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = serve(stream, &health);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        });
        Ok(Self {
            origin,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(mut stream: TcpStream, health: &str) -> io::Result<()> {
    // On Windows, accepted sockets can inherit the listener's nonblocking mode.
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(1)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut request = BufReader::new((&stream).take(8192));
    let mut line = String::new();
    request.read_line(&mut line)?;
    let mut words = line.split_ascii_whitespace();
    let method = words.next().unwrap_or_default().to_owned();
    let path = words.next().unwrap_or_default().to_owned();
    loop {
        line.clear();
        if request.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
    }
    let (status, kind, body) = match (method.as_str(), path.as_str()) {
        ("GET", "/health") => ("200 OK", "application/json", health.to_owned()),
        ("GET", "/amount") => ("200 OK", "application/json", r#"{"amount":42}"#.into()),
        ("GET", "/pass" | "/wrong-value") => {
            let adjustment = u8::from(path == "/wrong-value");
            let html = format!(
                r#"<!doctype html><meta charset="utf-8"><title>Chromium smoke</title>
<link rel="icon" href="data:,">
<main><h1>Chromium release smoke</h1><output id="amount"></output></main>
<script>
requestAnimationFrame(() => {{
  if (!/HeadlessChrome\/[0-9]+/.test(navigator.userAgent)) return;
  const amount = document.getElementById("amount");
  amount.textContent = String(6 * 7 + {adjustment});
  amount.dataset.ready = "true";
}});
</script>"#
            );
            ("200 OK", "text/html; charset=utf-8", html)
        }
        _ => ("404 Not Found", "text/plain", String::new()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn run_cli(cli: &Path, repo: &Path, state: &Path, case: &Path) -> Result<ExitStatus> {
    #[cfg(windows)]
    let mut command = owned_process::launch_command(cli)?;
    #[cfg(unix)]
    let mut command = command(cli);
    command
        .current_dir(repo)
        .args(["flow", "release-acceptance", "--args"])
        .arg(case.join("args.json"))
        .env_clear()
        .envs(
            [
                "PATH",
                "SYSTEMROOT",
                "SYSTEMDRIVE",
                "WINDIR",
                "PATHEXT",
                "COMSPEC",
            ]
            .into_iter()
            .filter_map(|key| env::var_os(key).map(|value| (key, value))),
        )
        .envs(
            [
                "HOME",
                "USERPROFILE",
                "APPDATA",
                "LOCALAPPDATA",
                "TEMP",
                "TMP",
                "TMPDIR",
            ]
            .into_iter()
            .map(|key| (key, state)),
        )
        .env("ZODCHI_HOME", state.join("zodchi"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", state.join("gitconfig"))
        .stdin(Stdio::null())
        .stdout(File::create(case.join("product-result.json"))?)
        .stderr(File::create(state.join("product.stderr.log"))?);
    owned_process::run(command)
}

#[cfg(windows)]
mod owned_process {
    use super::*;
    use std::{
        ffi::c_void,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        ptr::null_mut,
    };

    const GATED_CLI: &str = "--gated-cli";
    const BASIC_ACCOUNTING: i32 = 1; // JobObjectBasicAccountingInformation
    const EXTENDED_LIMITS: i32 = 9; // JobObjectExtendedLimitInformation
    const KILL_ON_CLOSE: u32 = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        memory_counters: [usize; 4],
    }

    #[repr(C)]
    #[derive(Default)]
    struct Accounting {
        times: [i64; 4],
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            job: RawHandle,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn QueryInformationJobObject(
            job: RawHandle,
            class: i32,
            info: *mut c_void,
            size: u32,
            returned: *mut u32,
        ) -> i32;
        fn TerminateJobObject(job: RawHandle, code: u32) -> i32;
    }

    pub(super) fn launch_command(cli: &Path) -> io::Result<Command> {
        let mut launcher = command(env::current_exe()?);
        launcher.arg(GATED_CLI).arg(cli);
        Ok(launcher)
    }

    pub(super) fn gated_cli() {
        let mut args = env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new(GATED_CLI)) {
            return;
        }
        let mut start = [0];
        // An EOF here means the parent could not assign the job or exited before doing so.
        if io::stdin().read_exact(&mut start).is_err() || start != [1] {
            std::process::exit(1);
        }
        let Some(cli) = args.next() else {
            std::process::exit(1);
        };
        match command(cli).args(args).stdin(Stdio::null()).status() {
            Ok(status) => std::process::exit(status.code().unwrap_or(1)),
            Err(error) => {
                eprintln!("Could not start candidate CLI: {error}");
                std::process::exit(1);
            }
        }
    }

    pub(super) fn run(mut command: Command) -> Result<ExitStatus> {
        let handle = unsafe { CreateJobObjectW(null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        // The unnamed job handle stays with the probe. Windows closes it even if the probe is killed.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = ExtendedLimits::default();
        limits.basic.flags = KILL_ON_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                EXTENDED_LIMITS,
                (&limits as *const ExtendedLimits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let mut child = command.stdin(Stdio::piped()).spawn()?;
        let mut gate = child.stdin.take().expect("launcher stdin is piped");
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            drop(gate);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not contain the candidate process: {error}").into());
        }
        // Only the contained launcher can start the candidate. A closed gate still lets wait
        // report a launcher startup failure with its original exit status.
        let _ = gate.write_all(&[1]);
        drop(gate);
        let status = wait(&mut child);
        // A surviving Chromium descendant can still be writing stderr or holding the profile.
        if let Err(error) = settle(job.as_raw_handle()) {
            let outcome = match status {
                Ok(exit) => format!("release-acceptance exited with {exit}"),
                Err(error) => error.to_string(),
            };
            return Err(
                format!("{outcome}. Could not settle the smoke process job: {error}").into(),
            );
        }
        status
    }

    fn active_processes(job: RawHandle) -> io::Result<u32> {
        let mut info = Accounting::default();
        if unsafe {
            QueryInformationJobObject(
                job,
                BASIC_ACCOUNTING,
                (&mut info as *mut Accounting).cast(),
                std::mem::size_of_val(&info) as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.active_processes)
    }

    fn settle(job: RawHandle) -> io::Result<()> {
        if active_processes(job)? == 0 {
            return Ok(());
        }
        if unsafe { TerminateJobObject(job, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while active_processes(job)? != 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "processes still active",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
}

#[cfg(unix)]
mod owned_process {
    use super::*;
    use std::os::unix::process::CommandExt;

    extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }

    pub(super) fn run(mut command: Command) -> Result<ExitStatus> {
        let mut child = command.process_group(0).spawn()?;
        let status = wait(&mut child);
        // The product normally closes the browser and finishes its adapter before returning.
        unsafe { kill(-(child.id() as i32), 9) };
        child.wait()?;
        status
    }
}

fn wait(child: &mut std::process::Child) -> Result<ExitStatus> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        require(Instant::now() < deadline, "release-acceptance timed out")?;
        thread::sleep(Duration::from_millis(50));
    }
}

fn retain_browser_failure(state: &Path, case: &Path) -> Result<bool> {
    // Each case has its own fresh home. The adapter can fail before the CLI emits a run ID.
    let flows = media::owned(state, "zodchi/flows")?;
    let mut entries = match fs::read_dir(&flows) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(run) = entries.next().transpose()? else {
        return Ok(false);
    };
    require(
        entries.next().is_none() && run.file_type()?.is_dir(),
        "Expected one product journal in the case home",
    )?;
    let id = run.file_name();
    let id = id.to_str().ok_or("Invalid product journal name")?;
    let log = media::owned(
        &flows,
        &format!("{id}/acceptance/{SCENARIO}/browser/tool.log"),
    )?;
    if !log.is_file() {
        return Ok(false);
    }
    let mut log = File::open(log)?;
    let bytes = log.metadata()?.len();
    log.seek(SeekFrom::Start(bytes.saturating_sub(DIAGNOSTIC_LIMIT)))?;
    let mut tail = Vec::new();
    log.take(DIAGNOSTIC_LIMIT).read_to_end(&mut tail)?;
    let sample_bytes = tail.len();
    let tail = String::from_utf8_lossy(&tail);

    // Keep fixed diagnostics from stderr. Raw lines may contain paths, URLs or environment values.
    let markers: Vec<_> = [
        "EISDIR",
        "ENOENT",
        "EACCES",
        "EPERM",
        "EINVAL",
        "ENOTDIR",
        "MODULE_NOT_FOUND",
        "ERR_MODULE_NOT_FOUND",
        "SyntaxError",
        "TypeError",
        "resolveMainPath",
        "Object.realpathSync",
        "node:internal/modules/run_main",
        "node:fs",
        "lstat",
        "browserType.launch",
    ]
    .into_iter()
    .filter(|marker| {
        tail.split(|ch: char| !ch.is_ascii_alphanumeric() && !"_:/.".contains(ch))
            .any(|token| {
                token == *marker
                    || token
                        .strip_prefix(*marker)
                        .is_some_and(|suffix| suffix.starts_with(':'))
            })
    })
    .collect();
    let node_version = tail.lines().find_map(|line| {
        let version = line.trim().strip_prefix("Node.js v")?;
        (version.len() <= 24
            && version.split('.').count() == 3
            && version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
        .then_some(version)
    });
    write_json(
        &case.join(DIAGNOSTIC),
        &json!({
            "source": "browser/tool.log", "bytes": bytes, "sampleBytes": sample_bytes,
            "truncated": bytes > DIAGNOSTIC_LIMIT, "markers": markers, "nodeVersion": node_version
        }),
    )?;
    Ok(true)
}

fn run_case(
    input: &Inputs,
    fixture: &Fixture,
    state: &Path,
    identity: &Value,
    negative: bool,
) -> Result<Value> {
    let name = if negative { "wrong-value" } else { "positive" };
    let case = input.out.join(name);
    let state = state.join(name);
    fs::create_dir(&case)?;
    fs::create_dir(&state)?;
    let outcome = check_case(input, fixture, &state, &case, name, identity, negative);
    match outcome {
        Ok(pass) => Ok(pass),
        Err(error) => match retain_browser_failure(&state, &case) {
            Ok(true) => Err(format!("{error} See {name}/{DIAGNOSTIC}.").into()),
            Ok(false) => Err(error),
            Err(diagnostic) => {
                Err(format!("{error} Could not retain browser diagnostic: {diagnostic}").into())
            }
        },
    }
}

fn check_case(
    input: &Inputs,
    fixture: &Fixture,
    state: &Path,
    case: &Path,
    name: &str,
    identity: &Value,
    negative: bool,
) -> Result<Value> {
    let selector = "#amount[data-ready=true]";
    let args = json!({
        "repo": input.repo, "head": input.head, "label": "Chromium release smoke",
        "baseUrl": fixture.origin, "health": { "path": "/health", "pointer": "/release/commit" },
        "browser": { "executable": input.chromium, "module": input.module, "isolation": "headless" },
        "scenarios": [{
            "id": SCENARIO,
            "steps": [{ "id": "render", "open": if negative { "/wrong-value" } else { "/pass" },
                "expect": { "selector": selector, "text": "42" }, "maxSeconds": if negative { 5 } else { 10 } }],
            "apiCheck": { "path": "/amount", "pointer": "/amount", "selector": selector }
        }]
    });
    write_json(&case.join("args.json"), &args)?;
    let exit = run_cli(&input.cli, &input.repo, state, case)?;
    let product = read_json(&case.join("product-result.json"))
        .map_err(|error| format!("{name} produced no JSON result (exit {exit}): {error}"))?;
    let id = product["runId"]
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .ok_or_else(|| {
            format!("{name} returned no run ID (exit {exit}). See its product result.")
        })?;
    let journal = state.join("zodchi/flows").join(id);
    let browser_dir = journal.join("acceptance").join(SCENARIO).join("browser");
    for (source, name) in [
        (journal.join("run.json"), "product-run.json"),
        (
            journal.join("receipts").join(SCENARIO).join("browser.json"),
            "browser.json",
        ),
        (browser_dir.join(FRAME), FRAME),
        (browser_dir.join("failure.png"), "failure.png"),
    ] {
        if source.is_file() {
            fs::copy(source, case.join(name))?;
        }
    }
    if exit.code() != Some(if negative { 2 } else { 0 }) {
        return Err(
            format!("{name} returned unexpected exit {exit}. See its product result.").into(),
        );
    }
    let plan = read_json(&case.join("product-run.json"))?;
    let browser = read_json(&case.join("browser.json"))?;
    let verdict = if negative { "fail" } else { "pass" };
    require(
        product == read_json(&journal.join("result.json"))?
            && product["workflow"] == "release-acceptance"
            && product["head"] == input.head
            && product["repo"] == json!(input.repo)
            && product["models"].is_null()
            && product["selected"] == json!([SCENARIO])
            && product["scenarios"] == json!([browser])
            && product["status"] == "finished"
            && product["verdict"] == verdict
            && product["approved"] == !negative
            && browser["id"] == SCENARIO
            && browser["status"] == verdict
            && browser["tool"]["isolation"] == "headless"
            && browser["tool"]["exitCode"] == 0,
        "Unexpected release-acceptance result or browser receipt",
    )?;
    let pinned = &plan["inputs"]["plan"]["browser"];
    require(
        pinned["module"] == identity["playwright"]["entry"]
            && pinned["executable"] == identity["chromium"]
            && pinned["storageState"].is_null()
            && pinned["baseUrl"] == fixture.origin
            && plan["head"] == input.head
            && plan["runId"] == id,
        "Product browser inputs differ from the isolated probe inputs",
    )?;
    let observed = &browser["observed"];
    let step = &observed["steps"][0];
    require(
        observed["status"] == verdict
            && observed["healthBefore"] == input.head
            && observed["steps"]
                .as_array()
                .is_some_and(|steps| steps.len() == 1)
            && step["id"] == "render"
            && step["status"] == verdict,
        "Missing exact health SHA or executed DOM step",
    )?;
    if negative {
        require(
            step["unmet"]
                == json!([{
                    "selector": selector, "matches": 1, "visible": true,
                    "expectedCount": 1, "textMatched": false
                }]),
            "Negative control must fail at the visible text assertion",
        )?;
    } else {
        require(
            observed["healthAfter"] == input.head
                && step["number"] == 1
                && step["unmet"].is_null()
                && observed["apiCheck"]
                    == json!({ "matches": 1, "visible": true, "text": "42",
                    "ui": 42, "api": 42, "difference": 0, "tolerance": 0 }),
            "The executed DOM/API comparison or final health SHA is missing",
        )?;
    }
    let filename = if negative { "failure.png" } else { FRAME };
    let mut screenshot = Value::Null;
    if !negative || observed["frames"] == json!([filename]) {
        let path = case.join(filename);
        let mut header = [0_u8; 24];
        File::open(&path)?.read_exact(&mut header)?;
        let actual = stamp(&path)?;
        let pin = &browser["frames"][0];
        require(
            observed["frames"] == json!([filename])
                && browser["frames"]
                    .as_array()
                    .is_some_and(|frames| frames.len() == 1)
                && fs::canonicalize(pin["path"].as_str().ok_or("Missing product frame path")?)?
                    == fs::canonicalize(browser_dir.join(filename))?
                && pin["bytes"] == actual["bytes"]
                && pin["sha256"] == actual["sha256"]
                && header[..16] == *b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"
                && header[16..20] == 1280_u32.to_be_bytes()
                && header[20..24] == 800_u32.to_be_bytes()
                && pin["width"] == 1280
                && pin["height"] == 800,
            "The actual 1280x800 PNG differs from the product screenshot receipt",
        )?;
        screenshot = json!({ "file": format!("{name}/{filename}"), "sha256": actual["sha256"],
            "bytes": actual["bytes"], "width": 1280, "height": 800 });
    }
    Ok(
        json!({ "runId": id, "exitCode": exit.code(), "verdict": verdict, "screenshot": screenshot,
        "result": format!("{name}/product-result.json"), "browserReceipt": format!("{name}/browser.json"),
        "resultSha256": stamp(&case.join("product-result.json"))?["sha256"],
        "browserReceiptSha256": stamp(&case.join("browser.json"))?["sha256"] }),
    )
}

fn probe(input: &mut Inputs, state: &Path, report: &mut Value) -> Result<()> {
    input.cli = file(&input.cli, "Candidate CLI")?;
    // The installed bin/zodchi launcher can dispatch to active DEV or update a managed release.
    let launcher_path = if cfg!(windows) {
        "bin/zodchi.exe"
    } else {
        "bin/zodchi"
    };
    require(
        !input.cli.ends_with(launcher_path),
        "Provide the built candidate executable outside the managed bin launcher path",
    )?;
    input.repo = fs::canonicalize(&input.repo)?;
    input.chromium = file(&input.chromium, "Dedicated Chromium")?;
    input.module = file(&input.module, "Playwright module")?;
    let sdk = input
        .module
        .parent()
        .ok_or("No Playwright package directory")?;
    let core = sdk
        .parent()
        .ok_or("No Playwright dependency directory")?
        .join("playwright-core");
    require(
        input
            .module
            .file_name()
            .is_some_and(|name| name == "index.js"),
        "Use Playwright's CommonJS index.js",
    )?;
    let identity = || -> Result<Value> {
        Ok(json!({
            "candidate": stamp(&input.cli)?, "chromium": stamp(&input.chromium)?,
            "playwright": { "version": SDK_VERSION, "entry": sdk_entry(sdk, "playwright")?,
                "coreEntry": sdk_entry(&core, "playwright-core")?,
                "coreBundle": stamp(&file(&core.join("lib/coreBundle.js"), "Playwright core bundle")?)? }
        }))
    };
    let before = identity()?;
    report["inputs"] = before.clone();
    let fixture = Fixture::start(&input.head)?;
    report["positive"] = run_case(input, &fixture, state, &before, false)?;
    report["negative"] = run_case(input, &fixture, state, &before, true)?;
    require(
        before == identity()?,
        "The candidate CLI, browser or SDK changed during the smoke",
    )
}

fn remove_private_state(dir: &Path) -> io::Result<()> {
    // On Windows child termination and the release of file handles can lag behind one another.
    for _ in 0..10 {
        if fs::remove_dir_all(dir).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    fs::remove_dir_all(dir)
}

fn execute() -> Result<()> {
    let mut input = inputs()?;
    fs::create_dir(&input.out)?;
    input.out = fs::canonicalize(&input.out)?;
    let state = input.out.join("private-state");
    fs::create_dir(&state)?;
    let mut report = json!({ "schemaVersion": 1, "head": input.head, "status": "fail" });
    let outcome = probe(&mut input, &state, &mut report);
    // Release the profile and journal only after copying the product's evidence.
    let cleanup = remove_private_state(&state);
    if let Err(error) = &cleanup {
        report["cleanupError"] = json!(error.to_string());
    }
    let outcome = outcome.and_then(|()| Ok(cleanup?));
    match &outcome {
        Ok(()) => report["status"] = json!("pass"),
        Err(error) => report["reason"] = json!(error.to_string()),
    }
    write_json(&input.out.join("smoke.json"), &report)?;
    outcome?;
    println!(
        "Chromium release smoke passed. Receipt at {}",
        input.out.join("smoke.json").display()
    );
    Ok(())
}

fn main() -> std::process::ExitCode {
    #[cfg(windows)]
    owned_process::gated_cli();
    match execute() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Chromium release smoke failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
