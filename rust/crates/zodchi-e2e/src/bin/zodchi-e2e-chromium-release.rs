//! Release-only end-to-end probe for the shipped release-acceptance command.

use serde_json::{json, Value};
use std::{
    env,
    error::Error,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const USAGE: &str = "Usage: zodchi-e2e-chromium-release --cli <file> --repo <dir> --head <full-sha> --chromium <file> --playwright <index.js> --out <new-dir>";
const SDK_VERSION: &str = "1.65.1";
const SCENARIO: &str = "chromium";
const FRAME: &str = "render-after.png";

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
    let bytes = fs::metadata(path)?.len();
    require(
        bytes > 0,
        &format!("Empty evidence or input file: {}", path.display()),
    )?;
    // Use the platform checksum utility so the test crate needs no new dependency.
    #[cfg(windows)]
    let output = command(
        PathBuf::from(env::var_os("SystemRoot").ok_or("Missing SystemRoot")?)
            .join("System32/certutil.exe"),
    )
    .arg("-hashfile")
    .arg(path)
    .arg("SHA256")
    .output()?;
    #[cfg(unix)]
    let output = {
        let mut hash = if cfg!(target_os = "macos") {
            let mut command = command("shasum");
            command.args(["-a", "256"]);
            command
        } else {
            command("sha256sum")
        };
        hash.stdin(File::open(path)?).output()?
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let digest = if cfg!(windows) {
        stdout
            .lines()
            .find(|line| is_digest(line.trim()))
            .map(str::trim)
    } else {
        stdout
            .split_whitespace()
            .next()
            .filter(|part| is_digest(part))
    };
    require(output.status.success(), "SHA-256 utility failed")?;
    let digest = digest.ok_or("SHA-256 utility returned no digest")?;
    Ok(json!({ "path": path, "bytes": bytes, "sha256": digest.to_ascii_lowercase() }))
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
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
        .stderr(File::create(case.join("product.stderr.log"))?);
    owned_process::run(command)
}

#[cfg(windows)]
mod owned_process {
    use super::*;
    use std::{ffi::c_void, os::windows::io::AsRawHandle};

    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    struct Job(Handle);

    impl Drop for Job {
        fn drop(&mut self) {
            // End any descendants still owned by this invocation.
            unsafe {
                TerminateJobObject(self.0, 1);
                CloseHandle(self.0);
            }
        }
    }

    pub(super) fn run(mut command: Command) -> Result<ExitStatus> {
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().into());
        }
        let job = Job(handle);
        let mut child = command.spawn()?;
        if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not contain the candidate process: {error}").into());
        }
        let status = wait(&mut child);
        drop(job);
        child.wait()?;
        status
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

fn run_case(
    input: &Inputs,
    fixture: &Fixture,
    state: &Path,
    identity: &Value,
    negative: bool,
) -> Result<Value> {
    let name = if negative { "wrong-value" } else { "positive" };
    let case = input.out.join(name);
    fs::create_dir(&case)?;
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
    let exit = run_cli(&input.cli, &input.repo, state, &case)?;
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
            && product["verdict"] == verdict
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
    match execute() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Chromium release smoke failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
