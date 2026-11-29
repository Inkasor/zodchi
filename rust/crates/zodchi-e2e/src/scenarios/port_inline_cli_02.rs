use super::{observe, Observations};
use crate::harness::{real_path, World};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const POLL: Duration = Duration::from_millis(25);
const CONDITION_TIMEOUT: Duration = Duration::from_secs(30);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const JOBS: [&str; 3] = ["q1", "q2", "q3"];

pub fn cli_three_jobs(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record(
        bin,
        out,
        scratch,
        "cli-three-jobs",
        true,
        |w, cmds, observations| {
            let result = three_jobs(w, cmds, observations);
            let cleanup = release_all(w, &JOBS);
            result.and(cleanup).map(|()| None)
        },
    )
}

pub fn cli_worker_outlives_job_object(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record(
        bin,
        out,
        scratch,
        "cli-worker-outlives-job-object",
        cfg!(windows),
        #[cfg(windows)]
        windows::survival,
        #[cfg(not(windows))]
        |_, _, _| unreachable!("Windows-only scenario"),
    )
}

pub fn cli_job_object_without_breakaway(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record(
        bin,
        out,
        scratch,
        "cli-job-object-without-breakaway",
        cfg!(windows),
        #[cfg(windows)]
        windows::fallback,
        #[cfg(not(windows))]
        |_, _, _| unreachable!("Windows-only scenario"),
    )
}

fn record(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    supported: bool,
    run: impl FnOnce(&mut World, &FixtureCommands, &mut Observations) -> io::Result<Option<String>>,
) -> io::Result<()> {
    let mut root = scratch.map(Path::to_path_buf);
    let mut commands = Vec::new();
    let mut assertions = Vec::new();
    let mut observations = Vec::new();
    let result = if supported {
        World::for_scenario(out, scratch, id).and_then(|mut w| {
            let result = FixtureCommands::new(&w, bin)
                .and_then(|cmds| run(&mut w, &cmds, &mut observations));
            root = Some(w.root);
            commands = w.commands;
            assertions = w.assertions;
            result
        })
    } else {
        Ok(Some("Windows only".into()))
    };
    let verdict = match &result {
        Ok(None) => "pass",
        Ok(Some(_)) => "skip",
        Err(error) if crate::startup_blocked(error) => "blocked",
        Err(_) => "fail",
    };
    let mut receipt = json!({
        "scenario": id,
        "root": root,
        "commands": commands,
        "assertions": assertions,
        "observations": observations,
        "verdict": verdict,
    });
    match &result {
        Ok(Some(reason)) => receipt["skip"] = json!(reason),
        Err(error) => receipt["error"] = json!(error.to_string()),
        Ok(None) => {}
    }
    fs::create_dir_all(out)?;
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    result.map(|_| ())
}

fn three_jobs(
    w: &mut World,
    cmds: &FixtureCommands,
    observations: &mut Observations,
) -> io::Result<()> {
    fs::write(w.zhome.join("config.json"), r#"{"maxParallelJobs":2}"#)?;
    cmds.init_repo(w)?;
    let submits = JOBS.map(|key| {
        let prompt = w.prompt(&format!("{key}.md"), &format!("job {key} HOLD:{key}\n"))?;
        Ok(args(&[
            "submit",
            "--role",
            "ask",
            "--key",
            key,
            "--prompt",
            &prompt.to_string_lossy(),
        ]))
    });
    let submits = submits.into_iter().collect::<io::Result<Vec<_>>>()?;
    let submitted = cmds.parallel(w, &submits)?;
    w.assertion(
        "three submits at once, each created".into(),
        submitted
            .iter()
            .all(|reply| reply.code == 0 && reply.json()["created"] == true),
    )?;

    until("two turns entered the fake", CONDITION_TIMEOUT, || {
        Ok((entered_keys(w, &JOBS)?.len() >= 2).then_some(()))
    })?;
    let entered = entered_keys(w, &JOBS)?;
    let waiting = JOBS.into_iter().find(|key| !entered.contains(key));
    observe(
        w,
        observations,
        "atLeastTwoTurnsEntered",
        json!({"entered": entered, "waiting": waiting}),
    );
    w.assertion("one job has not entered".into(), waiting.is_some())?;
    let waiting = waiting.expect("the assertion requires a waiting job");
    let queued = until(
        &format!("the worker of {waiting} is up and waiting for a place"),
        CONDITION_TIMEOUT,
        || {
            let reply = cmds.cli(w, &["job", "--key", waiting])?;
            let job = reply.json()["job"].clone();
            Ok(
                (job["status"] == "queued" && worker_pid(&job).is_some()).then_some(json!({
                    "key": waiting, "code": reply.code, "job": job,
                })),
            )
        },
    )?;
    let entered = entered_keys(w, &JOBS)?;
    observe(
        w,
        observations,
        "whileQueued",
        json!({"queued": queued, "entered": entered}),
    );
    w.assertion("still two in the fake".into(), entered.len() == 2)?;

    let first = JOBS
        .into_iter()
        .find(|&key| key != waiting)
        .expect("three job keys");
    w.release(first)?;
    w.wait_entered(waiting, CONDITION_TIMEOUT)?;
    observe(
        w,
        observations,
        "afterPlaceFreed",
        json!({
            "released": first, "waiting": waiting, "entered": entered_keys(w, &JOBS)?,
        }),
    );
    release_all(w, &JOBS)?;
    let waits = JOBS.map(|key| {
        let output = result_file(w, key);
        args(&[
            "wait",
            "--key",
            key,
            "--wait-sec",
            "60",
            "--out",
            &output.to_string_lossy(),
        ])
    });
    let finished = cmds.parallel(w, &waits)?;
    for (key, reply) in JOBS.into_iter().zip(finished) {
        let job = reply.json()["job"].clone();
        w.assertion(
            format!("{key} succeeded"),
            reply.code == 0 && job["status"] == "succeeded" && job["key"] == key,
        )?;
        let turns = turns(w, &format!("job {key} "))?;
        observe(
            w,
            observations,
            "jobResult",
            json!({
                "key": key,
                "turns": turns,
                "outputBytes": read_optional(&result_file(w, key))?,
            }),
        );
        w.assertion(format!("{key} ran once"), turns.len() == 1)?;
    }
    Ok(())
}

fn result_file(w: &World, key: &str) -> PathBuf {
    w.dir.join("out").join(format!("{key}.txt"))
}

fn entered_keys<'a>(w: &World, keys: &[&'a str]) -> io::Result<Vec<&'a str>> {
    let mut entered = Vec::new();
    for &key in keys {
        if marker(w, key).try_exists()? {
            entered.push(key);
        }
    }
    Ok(entered)
}

fn marker(w: &World, key: &str) -> PathBuf {
    w.codex.join(format!("fake-entered-{key}"))
}

fn release_all(w: &World, keys: &[&str]) -> io::Result<()> {
    let mut result = Ok(());
    for key in keys {
        result = result.and(w.release(key));
    }
    result
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn turns(w: &World, needle: &str) -> io::Result<Vec<Value>> {
    let bytes = read_optional(&w.codex.join("fake-turns.jsonl"))?.unwrap_or_default();
    let mut matches = Vec::new();
    for line in bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let turn: Value = serde_json::from_slice(line)?;
        let prompt = turn["prompt"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing fake turn prompt"))?;
        if prompt.contains(needle) {
            matches.push(turn);
        }
    }
    Ok(matches)
}

fn worker_pid(job: &Value) -> Option<u32> {
    job["workerPid"]
        .as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid > 0)
}

fn until<T>(
    what: &str,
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
                format!("timed out waiting for {what}"),
            ));
        }
        thread::sleep(POLL);
    }
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn executable(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

struct FixtureCommands {
    exe: PathBuf,
    env: Vec<(&'static str, String)>,
}

impl FixtureCommands {
    fn new(w: &World, bin: &Path) -> io::Result<Self> {
        let bin = real_path(bin)?;
        let mut exe = bin.join(executable("zodchi"));
        let fixture_name = executable("zodchi-e2e-fake-codex");
        let mut fake = bin.join(&fixture_name);
        if !fake.is_file() {
            fake = std::env::current_exe()?.with_file_name(fixture_name);
        }
        if !fake.is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!(
                "missing native fake Codex beside the candidate in {} or beside the E2E runner in {}",
                bin.display(), fake.display(),
            )));
        }
        if cfg!(windows) {
            // Detached workers may keep the executable open after the submitting process exits.
            let isolated_bin = w.root.join("bin");
            fs::create_dir(&isolated_bin)?;
            let copy = isolated_bin.join(executable("zodchi"));
            fs::copy(&exe, &copy)?;
            exe = copy;
        }
        let env = [
            ("HOME", w.home.clone()),
            ("USERPROFILE", w.home.clone()),
            ("ZODCHI_HOME", w.zhome.clone()),
            ("CODEX_HOME", w.codex.clone()),
            ("ZODCHI_ROLES", w.roles.clone()),
            ("ZODCHI_CODEX_BIN", fake),
            ("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot")),
        ]
        .map(|(key, path)| (key, path.to_string_lossy().into_owned()))
        .into();
        Ok(Self { exe, env })
    }

    fn init_repo(&self, w: &mut World) -> io::Result<()> {
        let repo = w.repo.clone();
        fs::create_dir_all(&repo)?;
        let (code, _, _) = self.run(
            w,
            Path::new("git"),
            &args(&[
                "-c",
                "init.defaultBranch=main",
                "init",
                "-q",
                &repo.to_string_lossy(),
            ]),
            &w.root.clone(),
        )?;
        w.assertion("git init repo".into(), code == 0)?;
        fs::write(repo.join(".gitignore"), ".agent-tmp/\n")
    }

    fn run(
        &self,
        w: &mut World,
        program: &Path,
        argv: &[String],
        cwd: &Path,
    ) -> io::Result<(i32, String, String)> {
        let env: Vec<_> = self
            .env
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        let result = w.command_with_env(program, argv, cwd, &env);
        if let Some(entry) = w.commands.last_mut() {
            entry["env"] = json!(env
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>());
        }
        result
    }

    fn cli(&self, w: &mut World, argv: &[&str]) -> io::Result<CommandOutput> {
        let (code, stdout, stderr) = self.run(w, &self.exe, &args(argv), &w.repo.clone())?;
        Ok(CommandOutput {
            code,
            stdout,
            stderr,
        })
    }

    fn parallel(&self, w: &mut World, batch: &[Vec<String>]) -> io::Result<Vec<CommandOutput>> {
        let mut results: Vec<_> = batch.iter().map(|_| None).collect();
        let mut pending = Vec::new();
        let cwd = w.repo.clone();
        for (index, argv) in batch.iter().enumerate() {
            match LiveCommand::start(w, &self.exe, argv, &cwd, &self.env) {
                Ok(child) => pending.push((index, child)),
                Err(error) => results[index] = Some(Err(error)),
            }
        }
        while !pending.is_empty() {
            let mut index = 0;
            while index < pending.len() {
                let result = match pending[index].1.poll(w) {
                    Ok(None) => {
                        index += 1;
                        continue;
                    }
                    Ok(Some(reply)) => Ok(reply),
                    Err(error) => Err(error),
                };
                let (slot, _) = pending.remove(index);
                results[slot] = Some(result);
            }
            if !pending.is_empty() {
                thread::sleep(POLL);
            }
        }
        results
            .into_iter()
            .map(|result| result.expect("every command was collected"))
            .collect()
    }
}

struct CommandOutput {
    code: i32,
    stdout: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    stderr: String,
}

impl CommandOutput {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or(Value::Null)
    }
}

// File-backed capture lets a submitter exit even if a detached worker inherits its streams.
// These invocations must stay in flight while the scenario observes other processes or starts other commands.
struct LiveCommand {
    child: Child,
    stdout: PathBuf,
    stderr: PathBuf,
    entry: Value,
    deadline: Instant,
}

impl LiveCommand {
    fn start(
        w: &mut World,
        program: &Path,
        argv: &[String],
        cwd: &Path,
        env: &[(&str, String)],
    ) -> io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let capture = w.root.join("outputs");
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let stdout = capture.join(format!("{sequence}.out"));
        let stderr = capture.join(format!("{sequence}.err"));
        let mut entry = json!({
            "program": program, "argv": argv, "cwd": cwd, "code": null,
            "stdout": null, "stderr": null, "timedOut": false,
            "env": env.iter().map(|(key, value)| (*key, value)).collect::<std::collections::BTreeMap<_, _>>(),
        });
        let spawned = (|| {
            fs::create_dir_all(capture)?;
            let mut command = Command::new(program);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            command
                .args(argv)
                .current_dir(cwd)
                .envs(env.iter().map(|(key, value)| (*key, value)))
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .stdin(Stdio::null())
                .stdout(File::create(&stdout)?)
                .stderr(File::create(&stderr)?)
                .spawn()
        })();
        match spawned {
            Ok(child) => Ok(Self {
                child,
                stdout,
                stderr,
                entry,
                deadline: Instant::now() + COMMAND_TIMEOUT,
            }),
            Err(error) => {
                entry["error"] = json!(error.to_string());
                w.commands.push(entry);
                Err(error)
            }
        }
    }

    fn poll(&mut self, w: &mut World) -> io::Result<Option<CommandOutput>> {
        let result = self.try_finish();
        if let Err(error) = &result {
            self.entry["error"] = json!(error.to_string());
        }
        if !matches!(&result, Ok(None)) {
            w.commands.push(std::mem::take(&mut self.entry));
        }
        result
    }

    fn try_finish(&mut self) -> io::Result<Option<CommandOutput>> {
        let status = match self.child.try_wait()? {
            Some(status) => status,
            None if Instant::now() < self.deadline => return Ok(None),
            None => {
                self.entry["timedOut"] = json!(true);
                self.child.kill()?;
                self.child.wait()?
            }
        };
        let code = status.code().unwrap_or(-1);
        self.entry["code"] = json!(code);
        let stdout_bytes = fs::read(&self.stdout)?;
        let stderr_bytes = fs::read(&self.stderr)?;
        let stdout = String::from_utf8_lossy(&stdout_bytes).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_bytes).into_owned();
        self.entry["stdoutBytes"] = json!(stdout_bytes);
        self.entry["stderrBytes"] = json!(stderr_bytes);
        self.entry["stdout"] = json!(stdout);
        self.entry["stderr"] = json!(stderr);
        if self.entry["timedOut"] == true {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
        }
        if code == -1073741502 {
            return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
        }
        Ok(Some(CommandOutput {
            code,
            stdout,
            stderr,
        }))
    }
}

impl Drop for LiveCommand {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

    // The shell owns the last job handle and submits from inside the job. Its child
    // uses inherited file streams so a surviving worker cannot keep the shell open.
    const JOB_OBJECT_SCRIPT: &str = r#"param([string]$Zodchi, [string]$Repo, [string]$Prompt, [string]$Key, [int]$Breakaway, [string]$Wait = '', [string]$FlowArgs = '')
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices;
public static class ZJob {
  [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr CreateJobObjectW(IntPtr a, IntPtr n);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool SetInformationJobObject(IntPtr j, int c, byte[] i, uint l);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool QueryInformationJobObject(IntPtr j, int c, byte[] i, uint l, IntPtr r);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool AssignProcessToJobObject(IntPtr j, IntPtr p);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool IsProcessInJob(IntPtr p, IntPtr j, out bool r);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);
  [DllImport("kernel32.dll")] public static extern IntPtr GetCurrentProcess();
}
"@
$self = [ZJob]::GetCurrentProcess()
# Only the survival case needs breakaway from an outer job object, so only it reads one and may skip. The fallback
# case reads nothing: it assigns this shell to its own job object below and fails if it cannot.
if ($Breakaway -eq 1) {
  $inJob = $false
  [void][ZJob]::IsProcessInJob($self, [IntPtr]::Zero, [ref]$inJob)
  if ($inJob) {
    $info = New-Object byte[] 144
    if (-not [ZJob]::QueryInformationJobObject([IntPtr]::Zero, 9, $info, 144, [IntPtr]::Zero)) { 'SKIP: the job object around this process cannot be read'; exit 0 }
    if (([BitConverter]::ToUInt32($info, 16) -band 0x1800) -eq 0) { 'SKIP: the job object around this process forbids breakaway, so no worker can leave one here'; exit 0 }
  }
}
$job = [ZJob]::CreateJobObjectW([IntPtr]::Zero, [IntPtr]::Zero)
$info = New-Object byte[] 144
# LimitFlags at offset 16: KILL_ON_JOB_CLOSE, with BREAKAWAY_OK as the job object of an agent's shell has it.
$flags = 0x2000
if ($Breakaway -eq 1) { $flags = $flags -bor 0x800 }
[BitConverter]::GetBytes([uint32]$flags).CopyTo($info, 16)
if (-not [ZJob]::SetInformationJobObject($job, 9, $info, 144)) { throw 'SetInformationJobObject failed' }
if (-not [ZJob]::AssignProcessToJobObject($job, $self)) { throw 'AssignProcessToJobObject failed' }
if ($FlowArgs) {
  $verify = @('flow', 'verify', 'HEAD', '--repo', $Repo, '--args', $FlowArgs, '--only', 'checks', '--detach')
  Remove-Item Env:ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS -ErrorAction SilentlyContinue
  $defaultOutput = & $Zodchi @verify
  $defaultCode = $LASTEXITCODE
  "FLOW_DEFAULT $defaultCode"
  $defaultReceipt = ($defaultOutput -join [Environment]::NewLine) | ConvertFrom-Json
  $env:ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS = '1'
  $hostOutput = & $Zodchi @verify
  $hostCode = $LASTEXITCODE
  "FLOW_HOST $hostCode"
  if ($hostCode -ne 0) { throw ($hostOutput -join [Environment]::NewLine) }
  $hostReceipt = ($hostOutput -join [Environment]::NewLine) | ConvertFrom-Json
  $worker = [ZJob]::OpenProcess(0x400, $false, $hostReceipt.pid) # PROCESS_QUERY_INFORMATION
  if ($worker -eq [IntPtr]::Zero) { throw 'Could not open the submitted Flow worker' }
  $inHostJob = $false
  try {
    if (-not [ZJob]::IsProcessInJob($worker, $job, [ref]$inHostJob)) { throw 'IsProcessInJob failed' }
  } finally {
    [void][ZJob]::CloseHandle($worker)
  }
  # The verification command waits for this gate, so submission and the job check precede completion.
  [IO.File]::WriteAllText($Wait, '')
  $doneOutput = & $Zodchi flow wait $hostReceipt.runId --timeout-min 0.5
  $doneCode = $LASTEXITCODE
  "FLOW_WAIT $doneCode"
  $doneReceipt = ($doneOutput -join [Environment]::NewLine) | ConvertFrom-Json
  [ordered]@{
    defaultCode = $defaultCode
    defaultReceipt = $defaultReceipt
    hostCode = $hostCode
    hostReceipt = $hostReceipt
    inHostJob = $inHostJob
    doneCode = $doneCode
    doneStatus = $doneReceipt.status
  } | ConvertTo-Json -Depth 8 -Compress
  exit 0
}
# Started without a pipe of this shell: a worker inherits the handles of its submitter on Windows, and a pipe it holds
# would keep this shell waiting until the job ends. Its output goes where this shell's goes (a file of the suite).
$start = New-Object System.Diagnostics.ProcessStartInfo
$start.FileName = $Zodchi
$start.Arguments = 'submit --role ask --key ' + $Key + ' --prompt "' + $Prompt + '" --root "' + $Repo + '"'
$start.UseShellExecute = $false
$submit = [System.Diagnostics.Process]::Start($start)
$submit.WaitForExit()
"SUBMITTED $($submit.ExitCode)"
if ($Wait) {
  $deadline = (Get-Date).AddSeconds(60)
  while (-not (Test-Path -LiteralPath $Wait)) {
    if ((Get-Date) -gt $deadline) { 'TIMEOUT: the scenario never asked to close the job object'; exit 1 }
    Start-Sleep -Milliseconds 25
  }
}
# This process ends here; with it the last handle of the job object closes and everything still inside it is killed.
"#;

    pub(super) fn survival(
        w: &mut World,
        cmds: &FixtureCommands,
        observations: &mut Observations,
    ) -> io::Result<Option<String>> {
        cmds.init_repo(w)?;
        let ps1 = script(w)?;
        let prompt = w.prompt("jo.md", "in a job object HOLD:jo\n")?;
        let result = (|| {
            let mut shell = Some(start_shell(w, cmds, &ps1, &prompt, "jo1", None)?);
            let ended = finish_shell(w, &mut shell)?.expect("shell was started");
            if let Some(reason) = ended
                .stdout
                .lines()
                .find_map(|line| line.strip_prefix("SKIP: "))
            {
                return Ok(Some(reason.trim().to_owned()));
            }
            w.assertion(
                "the shell in the job object submitted the job and ended".into(),
                submitted(&ended),
            )?;
            w.wait_entered("jo", CONDITION_TIMEOUT)?;
            observe(
                w,
                observations,
                "turnEnteredAfterShellExit",
                json!({
                    "hold": "jo", "markerBytes": fs::read(marker(w, "jo"))?,
                }),
            );

            let now = cmds.cli(w, &["job", "--key", "jo1"])?;
            let job = now.json()["job"].clone();
            let worker = worker_pid(&job);
            let alive = match worker {
                Some(pid) if job["status"] == "running" => Some(process_alive(pid)?),
                _ => None,
            };
            observe(
                w,
                observations,
                "afterShellExit",
                json!({"key": "jo1", "workerPid": worker, "workerAlive": alive}),
            );
            w.assertion(
                "the worker lives on after its shell's job object closed".into(),
                job["status"] == "running" && alive == Some(true),
            )?;
            w.release("jo")?;
            let done = cmds.cli(w, &["wait", "--key", "jo1", "--wait-sec", "60"])?;
            w.assertion(
                "the job finished".into(),
                done.code == 0 && done.json()["job"]["status"] == "succeeded",
            )?;
            Ok(None)
        })();
        let cleanup = w.release("jo");
        result.and_then(|outcome| cleanup.map(|()| outcome))
    }

    pub(super) fn fallback(
        w: &mut World,
        cmds: &FixtureCommands,
        observations: &mut Observations,
    ) -> io::Result<Option<String>> {
        cmds.init_repo(w)?;
        let ps1 = script(w)?;
        let prompt = w.prompt("jn.md", "no breakaway HOLD:jn\n")?;
        let gate = w.dir.join("close-the-job-object");
        let entered = marker(w, "jn");
        let mut shell = None;
        let result = (|| {
            shell = Some(start_shell(w, cmds, &ps1, &prompt, "jn1", Some(&gate))?);
            let ended_early = until(
                "the turn entered the fake, or the shell ended",
                CONDITION_TIMEOUT,
                || {
                    if let Some(ended) = poll_shell(w, &mut shell)? {
                        return Ok(Some(Some(ended)));
                    }
                    Ok(entered.try_exists()?.then_some(None))
                },
            )?;
            let entered_while_open = ended_early.is_none();
            observe(
                w,
                observations,
                "whileShellOpen",
                json!({
                    "hold": "jn", "markerBytes": read_optional(&entered)?, "shellExited": ended_early.is_some(),
                }),
            );
            let assertion = w.assertion(
                "the turn entered while the shell and its job object are still open".into(),
                entered_while_open,
            );
            if let Some(ended) = ended_early {
                let diagnostic: String = ended
                    .stdout
                    .chars()
                    .chain(ended.stderr.chars())
                    .take(400)
                    .collect();
                return Err(io::Error::other(format!(
                    "the shell ended before the turn entered (exit {}): {diagnostic}",
                    ended.code,
                )));
            }
            assertion?;

            let running = cmds.cli(w, &["job", "--key", "jn1"])?;
            let job = running.json()["job"].clone();
            let worker = worker_pid(&job);
            let alive = match worker {
                Some(pid) if job["status"] == "running" => Some(process_alive(pid)?),
                _ => None,
            };
            observe(
                w,
                observations,
                "workerWhileShellOpen",
                json!({"key": "jn1", "workerPid": worker, "workerAlive": alive}),
            );
            w.assertion(
                format!("the worker {} runs the turn", pid_label(worker)),
                job["status"] == "running" && alive == Some(true),
            )?;
            let worker = worker.expect("the assertion requires a live worker");

            let codex_pid = fs::read_to_string(&entered)?
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|&pid| pid > 0);
            let alive = codex_pid.map(process_alive).transpose()?;
            observe(
                w,
                observations,
                "codexWhileShellOpen",
                json!({"hold": "jn", "codexPid": codex_pid, "codexAlive": alive}),
            );
            w.assertion(
                format!("its Codex process {} is alive", pid_label(codex_pid)),
                alive == Some(true),
            )?;
            let codex_pid = codex_pid.expect("the assertion requires a live Codex process");

            fs::write(&gate, "")?;
            observe(
                w,
                observations,
                "closeRequested",
                json!({"gate": gate, "bytes": fs::read(&gate)?}),
            );
            let ended = finish_shell(w, &mut shell)?.expect("shell was still open");
            w.assertion("the submit had succeeded".into(), submitted(&ended))?;
            let worker_alive = wait_dead(
                worker,
                &format!("the worker {worker} died with the job object"),
            )?;
            observe(
                w,
                observations,
                "workerAfterJobClose",
                json!({"workerPid": worker, "workerAlive": worker_alive}),
            );
            let codex_alive = wait_dead(
                codex_pid,
                &format!("its Codex process {codex_pid} died with it"),
            )?;
            observe(
                w,
                observations,
                "codexAfterJobClose",
                json!({"codexPid": codex_pid, "codexAlive": codex_alive}),
            );

            let settled = cmds.cli(w, &["job", "--key", "jn1"])?;
            w.assertion(
                "a fresh look-up settles the job as unknown".into(),
                settled.code == 2 && settled.json()["job"]["status"] == "unknown",
            )?;
            Ok(None)
        })();

        // If an assertion fails while the shell is still open, close the job and collect
        // the shell's actual receipt before returning the assertion failure.
        let close = fs::write(&gate, "");
        let ended = finish_shell(w, &mut shell);
        let release = w.release("jn");
        if let Err(error) = &ended {
            if crate::startup_blocked(error) {
                return ended.map(|_| None);
            }
        }
        result.and_then(|outcome| close.and(ended).and(release).map(|()| outcome))?;
        flow_host_lifetime(w, cmds, observations, &ps1)?;
        Ok(None)
    }

    fn flow_host_lifetime(
        w: &mut World,
        cmds: &FixtureCommands,
        observations: &mut Observations,
        ps1: &Path,
    ) -> io::Result<()> {
        let repo = w.repo.clone();
        let (code, _, _) = cmds.run(
            w,
            Path::new("git"),
            &args(&[
                "-c",
                "user.name=E2E",
                "-c",
                "user.email=fixture",
                "commit",
                "--allow-empty",
                "-qm",
                "verify fixture",
            ]),
            &repo,
        )?;
        w.assertion("the Flow probe has a commit to verify".into(), code == 0)?;
        let gate = w.dir.join("release-host-owned-flow");
        let input = w.dir.join("host-verify.json");
        fs::write(
            &input,
            serde_json::to_vec(&json!({
                "checks": [concat!(
                    "node -e \"const fs = require('node:fs'); ",
                    "const timer = setInterval(() => { ",
                    "if (fs.existsSync(process.env.FLOW_HOST_GATE)) clearInterval(timer); ",
                    "}, 25);\""
                )],
                "tools": ["node"],
                "env": { "FLOW_HOST_GATE": gate },
            }))?,
        )?;
        let parameters = args(&[
            &repo.to_string_lossy(),
            "unused",
            "unused",
            "0",
            &gate.to_string_lossy(),
            &input.to_string_lossy(),
        ]);
        let mut shell = Some(start_job_shell(w, cmds, ps1, parameters)?);
        let ended = finish_shell(w, &mut shell)?.expect("shell was started");
        let receipt = ended
            .stdout
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line).ok())
            .ok_or_else(|| {
                io::Error::other(format!(
                    "Flow job-object probe did not return a receipt (exit {}): {}\n{}",
                    ended.code, ended.stdout, ended.stderr,
                ))
            })?;
        let refused = &receipt["defaultReceipt"];
        let started = &receipt["hostReceipt"];
        observe(w, observations, "flowHostLifetime", receipt.clone());
        w.assertion(
            "Flow without an opt-in refuses to detach from a non-breakaway shell job".into(),
            receipt["defaultCode"] == 2
                && refused["status"] == "stopped"
                && refused["stoppedAt"] == "start worker"
                && refused["infra"].as_str().is_some_and(|message| {
                    message.contains(
                        "Windows did not allow the Flow worker to leave the caller's job object",
                    )
                }),
        )?;
        w.assertion(
            "opted-in Flow submits an asynchronous worker inside the host job".into(),
            receipt["hostCode"] == 0
                && started["status"] == "submitted"
                && receipt["inHostJob"] == true,
        )?;
        w.assertion(
            "the host-owned Flow worker completes while its job is open".into(),
            ended.code == 0 && receipt["doneCode"] == 0 && receipt["doneStatus"] == "finished",
        )
    }

    fn pid_label(pid: Option<u32>) -> String {
        pid.map_or_else(|| "undefined".into(), |pid| pid.to_string())
    }

    fn script(w: &World) -> io::Result<PathBuf> {
        let path = w.dir.join("job-object.ps1");
        fs::write(&path, JOB_OBJECT_SCRIPT)?;
        Ok(path)
    }

    fn start_shell(
        w: &mut World,
        cmds: &FixtureCommands,
        ps1: &Path,
        prompt: &Path,
        key: &str,
        gate: Option<&Path>,
    ) -> io::Result<LiveCommand> {
        let mut parameters = args(&[
            &w.repo.to_string_lossy(),
            &prompt.to_string_lossy(),
            key,
            if gate.is_some() { "0" } else { "1" },
        ]);
        if let Some(gate) = gate {
            parameters.push(gate.to_string_lossy().into_owned());
        }
        start_job_shell(w, cmds, ps1, parameters)
    }

    fn start_job_shell(
        w: &mut World,
        cmds: &FixtureCommands,
        ps1: &Path,
        parameters: Vec<String>,
    ) -> io::Result<LiveCommand> {
        let mut argv = args(&[
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &ps1.to_string_lossy(),
            &cmds.exe.to_string_lossy(),
        ]);
        argv.extend(parameters);
        let mut env = cmds.env.clone();
        let local = w.home.join("AppData/Local");
        let roaming = w.home.join("AppData/Roaming");
        let temp = local.join("Temp");
        fs::create_dir_all(&temp)?;
        fs::create_dir_all(&roaming)?;
        env.extend([
            ("LOCALAPPDATA", local.to_string_lossy().into_owned()),
            ("APPDATA", roaming.to_string_lossy().into_owned()),
            ("TEMP", temp.to_string_lossy().into_owned()),
            ("TMP", temp.to_string_lossy().into_owned()),
        ]);
        LiveCommand::start(w, Path::new("powershell.exe"), &argv, &w.dir.clone(), &env)
    }

    fn submitted(shell: &CommandOutput) -> bool {
        shell.code == 0 && shell.stdout.contains("SUBMITTED 0")
    }

    fn poll_shell(
        w: &mut World,
        shell: &mut Option<LiveCommand>,
    ) -> io::Result<Option<CommandOutput>> {
        let Some(child) = shell else { return Ok(None) };
        let result = child.poll(w);
        if !matches!(&result, Ok(None)) {
            *shell = None;
        }
        if let Ok(Some(ended)) = &result {
            if let Some(code) = ended.stdout.lines().find_map(|line| {
                line.strip_prefix("SUBMITTED ")
                    .or_else(|| line.strip_prefix("FLOW_DEFAULT "))
                    .or_else(|| line.strip_prefix("FLOW_HOST "))
                    .or_else(|| line.strip_prefix("FLOW_WAIT "))
                    .filter(|code| matches!(*code, "-1073741502" | "3221225794"))
            }) {
                return Err(io::Error::other(format!(
                    "zodchi child STATUS_DLL_INIT_FAILED (exit {code})"
                )));
            }
        }
        result
    }

    fn finish_shell(
        w: &mut World,
        shell: &mut Option<LiveCommand>,
    ) -> io::Result<Option<CommandOutput>> {
        while shell.is_some() {
            if let Some(ended) = poll_shell(w, shell)? {
                return Ok(Some(ended));
            }
            thread::sleep(POLL);
        }
        Ok(None)
    }

    fn wait_dead(pid: u32, what: &str) -> io::Result<bool> {
        until(what, Duration::from_secs(10), || {
            let alive = process_alive(pid)?;
            Ok((!alive).then_some(alive))
        })
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
        fn WaitForSingleObject(handle: RawHandle, millis: u32) -> u32;
    }

    fn process_alive(pid: u32) -> io::Result<bool> {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(87) => Ok(false), // ERROR_INVALID_PARAMETER: no such PID.
                Some(5) => Ok(true),   // ERROR_ACCESS_DENIED: a process has the PID.
                _ => Err(error),
            };
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
            0 => Ok(false),  // WAIT_OBJECT_0: the process has exited.
            258 => Ok(true), // WAIT_TIMEOUT: it is still running.
            _ => Err(io::Error::last_os_error()),
        }
    }
}
