mod cpu_budget;
#[cfg(test)]
mod cpu_budget_tests;
mod rust_test;

use super::workspace::BoundStorage;
use super::*;
#[cfg(test)]
use cpu_budget::load_cpu_budget;
use cpu_budget::{budgeted_extra, cpu_control_note};
pub(super) use cpu_budget::{check_cpu_budget, CheckCpuBudget};

#[doc(hidden)]
pub struct WriterSetupEnvironment {
    extra: BTreeMap<String, String>,
    descendant_root: Option<PathBuf>,
    cpu_budget: Option<CheckCpuBudget>,
}

impl CheckSlot {
    #[doc(hidden)]
    pub fn prepare_writer_setup(
        &self,
        paths: &ProjectPaths,
        plan: &crate::verify::Plan,
    ) -> Result<WriterSetupEnvironment> {
        let bound = paths.bind_slot(self, None)?;
        let cpu_budget = check_cpu_budget(paths)?;
        let check_env = bound.bind_check_environment(plan)?;
        let extra = bound.bind_setup_environment(plan)?;
        bound.create_env_cache(&check_env)?;
        let descendant_root =
            matches!(bound.storage, BoundStorage::Lane).then(|| bound.check_root().to_path_buf());
        Ok(WriterSetupEnvironment {
            extra,
            descendant_root,
            cpu_budget,
        })
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn run_writer_setup_commands(
        &mut self,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        plan: &crate::verify::Plan,
        cwd: &Path,
        logs: &Path,
        limit: Duration,
        prepared: &WriterSetupEnvironment,
    ) -> Result<(Vec<Value>, bool)> {
        let descendant = prepared
            .descendant_root
            .as_deref()
            .map(|root| self.descendant_dir(root).map(Path::to_path_buf))
            .transpose()?;
        let environment = CommandEnvironment {
            repo: None,
            extra: Some(&prepared.extra),
        };
        let mut on = |phase: Phase, pid: u32, job: Option<&str>| {
            self.record(journal, step, attempt, phase, pid, job)
        };
        Ok(run_commands_with_descendant(
            &plan.setup,
            plan.setup_source,
            cwd,
            logs,
            limit,
            &environment,
            descendant.as_deref(),
            prepared.cpu_budget,
            true,
            &mut on,
        ))
    }
}

/// A browser override must leave inherited check variables and the frame output directory available.
pub fn valid_browser_variable(variable: &str) -> bool {
    !variable.is_empty()
        && variable.len() <= 128
        && variable
            .bytes()
            .enumerate()
            .all(|(i, b)| b == b'_' || b.is_ascii_uppercase() || (i > 0 && b.is_ascii_digit()))
        && !KEEP.iter().any(|key| key.eq_ignore_ascii_case(variable))
        && variable != "ZODCHI_ACCEPTANCE_FRAMES"
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn browser_variable_cases() -> Vec<(String, bool)> {
    let mut cases = vec![
        (DEFAULT_BROWSER_VARIABLE.into(), true),
        ("APP_TEST_CHROME".into(), true),
        ("_APP0".into(), true),
        ("A".repeat(128), true),
        ("PATH".into(), false),
        ("path".into(), false),
        ("TEMP".into(), false),
        ("ZODCHI_ACCEPTANCE_FRAMES".into(), false),
        ("1ABC".into(), false),
        ("A-B".into(), false),
        (String::new(), false),
        ("A".repeat(129), false),
    ];

    // Cover two-letter project prefixes uniformly for compatibility with existing pins.
    for first in 'A'..='Z' {
        for second in 'A'..='Z' {
            cases.push((format!("{first}{second}_TEST_CHROME"), true));
        }
    }
    cases
}

/// bash: `ZODCHI_BASH`, else on Windows the bash of Git for Windows (never the WSL launcher in System32), else
/// `bash` on PATH.
pub fn find_bash() -> PathBuf {
    if let Some(b) = std::env::var_os("ZODCHI_BASH").filter(|v| !v.is_empty()) {
        return PathBuf::from(b);
    }
    if cfg!(windows) {
        if let Ok(out) = command_without_window("git").arg("--exec-path").output() {
            // <git>/mingw64/libexec/git-core (or usr/libexec/git-core): bash is <git>/bin/bash.exe or <git>/usr/bin/bash.exe.
            let exec = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
            for up in exec.ancestors().skip(1).take(4) {
                for c in [
                    up.join("bin").join("bash.exe"),
                    up.join("usr").join("bin").join("bash.exe"),
                ] {
                    if c.is_file() {
                        return c;
                    }
                }
            }
        }
    }
    PathBuf::from("bash")
}

const MIN_GIT_VERSION: (u64, u64) = (2, 39);

pub fn git_version_supported(output: &str) -> Result<()> {
    let Some(word) = output
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("git version "))
        .and_then(|rest| rest.split_whitespace().next())
    else {
        return Ok(());
    };
    let mut parts = word.split('.');
    let parse_part = |part: &str| {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            None
        } else {
            part.parse::<u64>().ok()
        }
    };
    let Some(version) = parts
        .next()
        .and_then(parse_part)
        .zip(parts.next().and_then(parse_part))
    else {
        return Ok(());
    };
    if version < MIN_GIT_VERSION {
        return fail(format!(
            "Git 2.39 or newer is required, found {word}. Update Git and run the command again."
        ));
    }
    Ok(())
}

pub fn preflight() -> Result<()> {
    let program = find_bash();
    if cfg!(windows) && !program.is_file() {
        return zodchi_core::util::fail("Git Bash is required to run the configured checks. Install Git for Windows or set ZODCHI_BASH to the Bash executable.");
    }
    let mut command = command_without_window(&program);
    command
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = match command.status() {
        Ok(status) if status.success() => None,
        Ok(status) => Some(status.to_string()),
        Err(error) => Some(error.to_string()),
    };
    if let Some(status) = status {
        return fail(format!(
            "The configured checks require Bash, but {} could not run ({status}).",
            program.display()
        ));
    }
    let output = command_without_window("git")
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| GatewayError(format!("Git is required, but `git --version` could not run ({error}). Install Git 2.39 or newer.")))?;
    if !output.status.success() {
        return fail(format!(
            "Git is required, but `git --version` could not run ({}). Install Git 2.39 or newer.",
            output.status
        ));
    }
    git_version_supported(&String::from_utf8_lossy(&output.stdout))
}

pub fn preflight_tools(tools: &[String]) -> Result<()> {
    if tools.is_empty() {
        return Ok(());
    }
    let out = command_without_window(find_bash())
        .args([
            "-c",
            "for tool; do command -v \"$tool\" >/dev/null || printf '%s\\n' \"$tool\"; done",
            "zodchi-tool-check",
        ])
        .args(tools)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            GatewayError(format!(
                "Could not inspect the verification tools on PATH: {error}"
            ))
        })?;
    let missing = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return zodchi_core::util::fail("Could not inspect the verification tools on PATH.");
    }
    let missing: Vec<_> = missing.lines().collect();
    if !missing.is_empty() {
        let hint = if cfg!(windows) && missing.iter().any(|name| matches!(*name, "dlltool" | "as"))
        {
            " Put a folder containing dlltool.exe and as.exe on PATH for the Windows GNU Rust toolchain, or use the MSVC Rust toolchain."
        } else {
            " Install them and make them available on PATH."
        };
        return fail(format!(
            "Verification environment is missing required tools: {}.{hint}",
            missing.join(", ")
        ));
    }
    Ok(())
}

pub fn record_process(
    journal: &mut crate::journal::Journal,
    step: &str,
    attempt: u32,
    phase: Phase,
    pid: u32,
) -> bool {
    let event = match phase {
        Phase::Started => {
            json!({ "kind": "check started", "step": step, "attempt": attempt, "pid": pid, "start": process_start(pid) })
        }
        Phase::Ended => {
            json!({ "kind": "check ended", "step": step, "attempt": attempt, "pid": pid })
        }
    };
    journal.append(event).is_ok()
}

/// Ends what a check command left in its process group (Unix: a check leads its own group). An error only when the
/// group could not be signalled at all; no group left is not one.
pub fn end_group(pid: u32) -> std::result::Result<(), String> {
    #[cfg(unix)]
    {
        // Exit 1 is "no such group" (or not ours): nothing of the check runs there.
        let status = command_without_window("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stderr(Stdio::null())
            .status();
        if let Err(e) = status {
            return Err(format!(
                "kill could not start for the process group {pid}: {e}"
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
    Ok(())
}

/// Settle commands from earlier attempts before executing checks again.
pub fn reap_unended(journal: &mut crate::journal::Journal) -> Result<()> {
    let events = journal.events();
    let open: Vec<_> = events
        .iter()
        .filter(|start| start["kind"] == "check started")
        .filter(|start| {
            !events.iter().any(|end| {
                end["kind"] == "check ended"
                    && end["step"] == start["step"]
                    && end["attempt"] == start["attempt"]
                    && end["pid"] == start["pid"]
                    && end["seq"].as_u64().unwrap_or(0) > start["seq"].as_u64().unwrap_or(0)
            })
        })
        .cloned()
        .collect();
    for event in open {
        let state = settle_process(&event, event["step"].as_str().unwrap_or("?"))?;
        journal.append(json!({ "kind": "check ended", "step": event["step"], "attempt": event["attempt"], "pid": event["pid"], "reaped": state }))?;
    }
    Ok(())
}

pub(super) fn settle_process(event: &Value, step: &str) -> Result<&'static str> {
    #[cfg(windows)]
    if let Some(name) = event["job"].as_str() {
        windows_job::settle_named(name).map_err(|error| {
            GatewayError(format!(
                "Cannot settle the process job of {step} left by an earlier run: {error}."
            ))
        })?;
        return Ok("stopped");
    }
    let pid = event["pid"].as_i64().unwrap_or(0);
    let state = stop_process(pid, event["start"].as_str());
    // On Unix a check owns its process group, which can outlive the group leader.
    let group = match state {
        "absent" | "stopped" => end_group(pid as u32),
        "other" => Ok(()),
        _ => Err(format!(
            "it is still running and could not be stopped ({state})"
        )),
    };
    group.map_err(|why| GatewayError(format!("a check command (pid {pid}) of {step} left by an earlier run: {why}. Stop it, then resume")))?;
    Ok(state)
}

pub(crate) fn keep_environment(command: &mut Command) {
    command.env_clear();
    for key in KEEP {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

pub(super) fn check_environment(command: &mut Command, descendant_dir: Option<&Path>) {
    keep_environment(command);
    if let Some(dir) = descendant_dir {
        command.env(CHECK_SLOT_DIR, dir);
        command.env(NESTED_CHECK_SLOT, "1");
    }
    // The check job owns the lifetime of its descendants, including detached Flow workers.
    #[cfg(windows)]
    command.env("ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS", "1");
}

#[allow(clippy::too_many_arguments)]
fn check_command(
    bash: &Path,
    cmd: &str,
    cwd: &Path,
    log: &Path,
    environment: &CommandEnvironment<'_>,
    descendant_dir: Option<&Path>,
    budget: Option<CheckCpuBudget>,
    inherited: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Command {
    let mut command = command_without_window(bash);
    command
        .arg("-c")
        .arg(GATE)
        .arg("zodchi-check")
        .arg(cmd)
        .current_dir(cwd);
    check_environment(&mut command, descendant_dir);
    if let Some(log_dir) = log.parent() {
        command.env("LOG_DIR", log_dir);
    }
    if let Some(repo) = environment.repo {
        command.env("ZODCHI_VERIFY_REPOSITORY", repo);
    }
    let capped = budget.map(|budget| budgeted_extra(environment.extra, budget, inherited));
    for (key, value) in capped.as_ref().or(environment.extra).into_iter().flatten() {
        command.arg(format!("{key}={value}"));
    }
    command
}

/// Open the gate only once the child is contained and the journal has its identity.
/// Return evidence only after the shell and anything it started have been stopped.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_one(
    bash: &Path,
    cmd: &str,
    cwd: &Path,
    log: &Path,
    limit: Duration,
    environment: &CommandEnvironment<'_>,
    descendant_dir: Option<&Path>,
    on_start: impl FnOnce(u32, Option<&str>) -> Result<()>,
) -> Result<(CommandExit, bool)> {
    run_one_inner(
        bash,
        cmd,
        cwd,
        log,
        limit,
        environment,
        descendant_dir,
        None,
        on_start,
    )
    .map(|(exit, _, timed_out)| (exit, timed_out))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_one_for_batch(
    bash: &Path,
    cmd: &str,
    source: &str,
    cwd: &Path,
    log: &Path,
    limit: Duration,
    environment: &CommandEnvironment<'_>,
    descendant_dir: Option<&Path>,
    budget: Option<CheckCpuBudget>,
    on_start: impl FnOnce(u32, Option<&str>) -> Result<()>,
) -> Result<(Option<u32>, Value)> {
    use std::io::Seek;
    let (exit, file, timed_out) = run_one_inner(
        bash,
        cmd,
        cwd,
        log,
        limit,
        environment,
        descendant_dir,
        budget,
        on_start,
    )?;
    let mut row = exit.observed_evidence(cmd, source, log, timed_out);
    rust_test::inspect(&mut row, || {
        let mut file = file.ok_or_else(|| std::io::Error::other("no owned log"))?;
        file.rewind()?;
        Ok(file)
    });
    Ok((exit.pid, row))
}

#[allow(clippy::too_many_arguments)]
fn run_one_inner(
    bash: &Path,
    cmd: &str,
    cwd: &Path,
    log: &Path,
    limit: Duration,
    environment: &CommandEnvironment<'_>,
    descendant_dir: Option<&Path>,
    budget: Option<CheckCpuBudget>,
    on_start: impl FnOnce(u32, Option<&str>) -> Result<()>,
) -> Result<(CommandExit, Option<File>, bool)> {
    let started = Instant::now();
    let no_start = |note: String| {
        Ok((
            CommandExit {
                note,
                ..CommandExit::default()
            },
            None,
            false,
        ))
    };
    // Keep the new log open through settlement so a path replacement cannot redirect the excerpt.
    let (file, owned_log) = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(log)
    {
        Ok(file) => (file, true),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let Ok(file) = File::create(log) else {
                return no_start("the log could not be created".into());
            };
            (file, false)
        }
        Err(_) => return no_start("the log could not be created".into()),
    };
    #[allow(unused_mut)]
    let mut c = check_command(
        bash,
        cmd,
        cwd,
        log,
        environment,
        descendant_dir,
        budget,
        |key| std::env::var_os(key),
    );
    #[cfg(windows)]
    let job = windows_job::Job::new()
        .map_err(|error| GatewayError(format!("Cannot create the check process job: {error}.")))?;
    #[cfg(windows)]
    let budget_note = cpu_control_note(budget, |rate| Some(job.set_cpu_hard_cap(rate)));
    #[cfg(not(windows))]
    let budget_note = cpu_control_note(budget, |_| None);
    #[cfg(windows)]
    let spawned = job
        .spawn(&c, &file)
        .map(|(child, stdin)| (child, Some(stdin)));
    #[cfg(not(windows))]
    let spawned = {
        let (Ok(out), Ok(err)) = (file.try_clone(), file.try_clone()) else {
            return no_start("the log could not be opened twice".into());
        };
        c.stdin(Stdio::piped())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        c.spawn().map(|mut child| {
            let stdin = child.stdin.take();
            (child, stdin)
        })
    };
    let (mut child, mut stdin) = match spawned {
        Ok(spawned) => spawned,
        Err(e) => return no_start(format!("bash could not start ({}): {e}", bash.display())),
    };
    let pid = child.id();
    #[cfg(windows)]
    let job_name = Some(job.name());
    #[cfg(not(windows))]
    let job_name = None;
    let go = on_start(pid, job_name).and_then(|_| {
        stdin
            .as_mut()
            .ok_or_else(|| GatewayError("The check gate has no input pipe.".into()))?
            .write_all(b"go\n")
            .map_err(|error| GatewayError(format!("Cannot open the check gate: {error}.")))
    });
    drop(stdin);
    let (code, note, shell_ended, timed_out) = if go.is_ok() {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => break (status.code(), String::new(), true, false),
                Ok(None) if started.elapsed() > limit => {
                    break (
                        None,
                        format!("stopped at its time limit of {} s", limit.as_secs()),
                        false,
                        true,
                    )
                }
                Ok(None) => pause(100),
                Err(e) => break (None, format!("waiting for it failed: {e}"), false, false),
            }
        }
    } else {
        (None, String::new(), false, false)
    };
    #[cfg(windows)]
    {
        let _ = shell_ended;
        drop(child);
        job.settle().map_err(|error| {
            GatewayError(format!("Cannot settle the check process job: {error}."))
        })?;
    }
    #[cfg(not(windows))]
    {
        end_group(pid).map_err(GatewayError)?;
        if !shell_ended {
            let _ = child.kill();
            child.wait()?;
        }
    }
    go?;
    let note = if note.is_empty() {
        budget_note
    } else if budget_note.is_empty() {
        note
    } else {
        format!("{note} {budget_note}")
    };
    let ms = started.elapsed().as_millis() as u64;
    let (excerpt, held) = if owned_log && code != Some(0) {
        (stopped_excerpt(file, cwd, environment.repo), None)
    } else if owned_log && code == Some(0) {
        (None, Some(file))
    } else {
        (None, None)
    };
    Ok((
        CommandExit {
            pid: Some(pid),
            code,
            ms,
            note,
            excerpt,
        },
        held,
        timed_out,
    ))
}

/// Runs a list of commands in order, each to its end. Every entry of the evidence holds the command, its source,
/// its real exit code (null when it did not end by itself) and its log. `on` records the start and the end of each
/// command; the second value is false when it could not, and then no further command starts.
pub fn run_list(
    cmds: &[String],
    source: &str,
    cwd: &Path,
    logs: &Path,
    limit: Duration,
    on: &mut dyn FnMut(Phase, u32) -> bool,
) -> (Vec<Value>, bool) {
    run_legacy_commands(cmds, source, cwd, logs, limit, false, on)
}

pub fn run_setup(
    cmds: &[String],
    source: &str,
    cwd: &Path,
    logs: &Path,
    limit: Duration,
    on: &mut dyn FnMut(Phase, u32) -> bool,
) -> (Vec<Value>, bool) {
    run_legacy_commands(cmds, source, cwd, logs, limit, true, on)
}

pub(super) fn run_legacy_commands(
    cmds: &[String],
    source: &str,
    cwd: &Path,
    logs: &Path,
    limit: Duration,
    stop_on_failure: bool,
    on: &mut dyn FnMut(Phase, u32) -> bool,
) -> (Vec<Value>, bool) {
    run_commands(
        cmds,
        source,
        cwd,
        logs,
        limit,
        &CommandEnvironment::default(),
        stop_on_failure,
        &mut |phase, pid, _| {
            if on(phase, pid) {
                Ok(())
            } else {
                fail("Could not record the check process.")
            }
        },
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_commands(
    cmds: &[String],
    source: &str,
    cwd: &Path,
    logs: &Path,
    limit: Duration,
    environment: &CommandEnvironment<'_>,
    stop_on_failure: bool,
    on: &mut ProcessObserver<'_>,
) -> (Vec<Value>, bool) {
    run_commands_with_descendant(
        cmds,
        source,
        cwd,
        logs,
        limit,
        environment,
        None,
        None,
        stop_on_failure,
        on,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_commands_with_descendant(
    cmds: &[String],
    source: &str,
    cwd: &Path,
    logs: &Path,
    limit: Duration,
    environment: &CommandEnvironment<'_>,
    descendant_dir: Option<&Path>,
    budget: Option<CheckCpuBudget>,
    stop_on_failure: bool,
    on: &mut ProcessObserver<'_>,
) -> (Vec<Value>, bool) {
    let bash = find_bash();
    let _ = fs::create_dir_all(logs);
    let mut out = Vec::new();
    for (i, cmd) in cmds.iter().enumerate() {
        let log = command_log(logs, source, i + 1);
        let exit = if budget.is_some() {
            run_one_inner(
                &bash,
                cmd,
                cwd,
                &log,
                limit,
                environment,
                descendant_dir,
                budget,
                |pid, job| on(Phase::Started, pid, job),
            )
            .map(|(exit, _, timed_out)| (exit, timed_out))
        } else {
            run_one(
                &bash,
                cmd,
                cwd,
                &log,
                limit,
                environment,
                descendant_dir,
                |pid, job| on(Phase::Started, pid, job),
            )
        };
        let (exit, timed_out) = match exit {
            Ok(exit) => exit,
            Err(error) => {
                // A failed start record leaves the gate closed. Keep the attempted command and its log in the evidence.
                let failed = CommandExit {
                    note: error.0,
                    ..CommandExit::default()
                };
                out.push(failed.evidence(cmd, source, &log));
                return (out, false);
            }
        };
        out.push(exit.observed_evidence(cmd, source, &log, timed_out));
        if exit
            .pid
            .is_some_and(|pid| on(Phase::Ended, pid, None).is_err())
        {
            return (out, false);
        }
        if stop_on_failure && exit.code != Some(0) {
            break;
        }
    }
    (out, true)
}

pub(super) fn command_log(logs: &Path, source: &str, number: usize) -> PathBuf {
    logs.join(format!("{}-{number}.log", source.replace(['.', ' '], "-")))
}
