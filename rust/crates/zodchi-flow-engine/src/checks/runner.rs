mod cpu_budget;
#[cfg(test)]
mod cpu_budget_tests;
mod rust_test;
#[cfg(test)]
mod temp_tests;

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
        let temp = RoundTemp::for_attempt(cwd, journal, step, attempt)?;
        let mut extra = prepared.extra.clone();
        temp.bind(&mut extra);
        let environment = CommandEnvironment {
            repo: None,
            extra: Some(&extra),
        };
        let mut index = 0usize;
        let mut on = |phase: Phase, pid: u32, job: Option<&str>| {
            if matches!(phase, Phase::Started) {
                index += 1;
                accounting::reset();
            }
            let event =
                json!({ "step": step, "attempt": attempt, "pid": pid, "commandIndex": index });
            match phase {
                Phase::Started => self.record_start(journal, event, pid, job)?,
                Phase::Ended => self.record_end(journal, event)?,
            }
            if matches!(phase, Phase::Ended) {
                accounting::command(journal, step, attempt, index, accounting::take())?;
            }
            Ok(())
        };
        let result = run_commands_with_descendant(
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
        );
        drop(on);
        temp.finish(journal, step, attempt);
        Ok(result)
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
        accounting::reset();
        let state = settle_process(&event, event["step"].as_str().unwrap_or("?"))?;
        if let (Some(step), Some(attempt)) = (
            event["step"].as_str(),
            event["attempt"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok()),
        ) {
            // Some callers stop immediately after reaping an ambiguous child.
            if let Some(temp) = RoundTemp::recorded(None, journal, step, attempt) {
                temp.finish(journal, step, attempt);
            }
        }
        journal.append(json!({ "kind": "check ended", "step": event["step"], "attempt": event["attempt"], "pid": event["pid"], "reaped": state }))?;
        if let (Some(step), Some(attempt), Some(index)) = (
            event["step"].as_str(),
            event["attempt"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok()),
            event["commandIndex"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0),
        ) {
            accounting::command(journal, step, attempt, index, accounting::take())?;
        }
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

/// A short-lived directory owned by the process running a check round.
pub(super) struct RoundTemp {
    path: PathBuf,
}

impl RoundTemp {
    fn record_name(step: &str, attempt: u32) -> String {
        format!("check-temp-{}-{attempt}.json", sha256_hex(step))
    }

    // Keep the round Temp path short: test fixtures nest Git repositories in it, and Windows
    // Git fails past 260 characters. Check workspaces under `<home>/flow-checks/<key>` use
    // `<home>/t/<6 hex of the workspace path>`; other layouts use `<workspace>/t`.
    pub(super) fn temp_root(root: &Path) -> PathBuf {
        let workspace = root.parent().unwrap_or(root);
        match workspace.parent() {
            Some(group) if group.file_name().is_some_and(|name| name == "flow-checks") => {
                let key = sha256_hex(workspace.to_string_lossy().as_bytes());
                group.parent().unwrap_or(group).join("t").join(&key[..6])
            }
            _ => workspace.join("t"),
        }
    }

    pub(super) fn sweep(checkout: &Path) {
        let root = Self::temp_root(checkout);
        let parent = root.parent().expect("check workspace");
        if !fs::symlink_metadata(parent).is_ok_and(|meta| ordinary_directory(&meta))
            || !fs::symlink_metadata(&root).is_ok_and(|meta| ordinary_directory(&meta))
        {
            return;
        }
        let Ok(entries) = fs::read_dir(&root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if ordinary_directory(&meta) {
                let owner_file = Self::owner_path(&path);
                let owner = read_stored(&owner_file).unwrap_or(Value::Null);
                if owner["start"].is_string() && journal::live_pid(&owner).is_some() {
                    continue;
                }
                if Self::finish_stale(checkout, &path, &owner).is_none()
                    && remove_entry(&path).is_ok()
                {
                    let _ = fs::remove_file(owner_file);
                }
            } else if meta.is_file() && path.extension().is_some_and(|ext| ext == "owner") {
                // A cut can leave just the sidecar, before mkdir or after removal.
                let folder = path.with_extension("");
                if fs::symlink_metadata(folder).is_err_and(|err| err.kind() == ErrorKind::NotFound)
                    && read_stored(&path)
                        .as_ref()
                        .and_then(journal::live_pid)
                        .is_none()
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    // Record stale leftovers when the original journal is still accessible.
    fn finish_stale(checkout: &Path, path: &Path, owner: &Value) -> Option<()> {
        let dir = Path::new(owner["journal"].as_str()?);
        let step = owner["step"].as_str()?;
        let attempt = u32::try_from(owner["attempt"].as_u64()?).ok()?;
        let id = dir.file_name()?.to_str()?;
        let (mut journal, _) = Journal::open(dir.parent()?.parent()?, id).ok()?;
        if journal.dir != dir || journal.active() {
            return None;
        }
        let _lock = journal.lock().ok()?;
        journal.load_for_shutdown().ok()?;
        let temp = Self::recorded(Some(checkout), &journal, step, attempt)?;
        if temp.path != path {
            return None;
        }
        temp.finish(&mut journal, step, attempt);
        Some(())
    }

    fn owner_path(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(".owner");
        name.into()
    }

    pub(super) fn for_attempt(
        checkout: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
    ) -> Result<Self> {
        let pid = std::process::id();
        let start = process_start(pid)
            .ok_or_else(|| GatewayError(format!("Cannot identify check Temp owner {pid}.")))?;
        let owner = json!({ "pid": pid, "start": start, "journal": journal.dir, "step": step, "attempt": attempt });
        if let Some(temp) = Self::recorded(Some(checkout), journal, step, attempt) {
            write_json_atomic(&Self::owner_path(&temp.path), &owner)?;
            return Ok(temp);
        }

        let root = Self::temp_root(checkout);
        let parent = root.parent().expect("check workspace");
        fs::create_dir_all(parent)?;
        if !ordinary_directory(&fs::symlink_metadata(parent)?) {
            return fail("Check Temp requires an ordinary workspace directory.");
        }
        ensure_ordinary_dirs(parent, &root)?;
        Self::sweep(checkout);
        let path = root.join(format!(".zt-{:06x}", rand::random::<u32>() & 0xff_ffff));
        let record = Self::record_name(step, attempt);
        journal.write_value(
            &record,
            &json!({ "path": path, "seq": journal.events().len() }),
        )?;
        write_json_atomic(&Self::owner_path(&path), &owner)?;
        fs::create_dir(&path)?;
        Ok(Self { path })
    }

    fn recorded(
        checkout: Option<&Path>,
        journal: &Journal,
        step: &str,
        attempt: u32,
    ) -> Option<Self> {
        let record = Self::record_name(step, attempt);
        let saved = journal.read_value(&record);
        let created = saved
            .as_ref()
            .or_else(|| journal.last("check temp created", step, attempt))?;
        let path = PathBuf::from(created["path"].as_str()?);
        let root = path.parent()?;
        if !(root.file_name()? == "t"
            || root
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == "t")
            || root.file_name()? == "tmp")
            || checkout.is_some_and(|checkout| Self::temp_root(checkout) != root)
            || !path.file_name()?.to_str()?.starts_with(".zt-")
        {
            return None;
        }
        if fs::symlink_metadata(root.parent()?).is_ok_and(|meta| !ordinary_directory(&meta)) {
            return None;
        }
        match fs::symlink_metadata(root) {
            Ok(meta) if ordinary_directory(&meta) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let _ = fs::remove_file(journal.file(&record));
                return None;
            }
            _ => return None,
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if ordinary_directory(&meta) => Some(Self { path }),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let _ = fs::remove_file(Self::owner_path(&path));
                let _ = fs::remove_file(journal.file(&record));
                None
            }
            _ => None,
        }
    }

    pub(super) fn reconcile(root: &Path, journal: &mut Journal, step: &str, attempt: u32) {
        if let Some(temp) = Self::recorded(Some(root), journal, step, attempt) {
            temp.finish(journal, step, attempt);
        }
    }

    pub(super) fn bind(&self, env: &mut BTreeMap<String, String>) {
        env.retain(|name, _| {
            !["TMP", "TEMP", "TMPDIR"]
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
        });
        for name in ["TMP", "TEMP", "TMPDIR"] {
            env.insert(name.into(), self.path.to_string_lossy().into_owned());
        }
    }

    fn leftovers(&self) -> Value {
        fn measure(path: &Path, mut prefixes: Option<&mut BTreeMap<String, u64>>) -> (u64, u64) {
            let Ok(entries) = fs::read_dir(path) else {
                return (0, 0);
            };
            let mut count = 0;
            let mut bytes = 0;
            for entry in entries.flatten() {
                count += 1;
                if let Some(prefixes) = prefixes.as_deref_mut() {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    let prefix = name
                        .rsplit_once('-')
                        .map_or_else(|| name.to_string(), |(prefix, _)| format!("{prefix}-*"));
                    *prefixes.entry(prefix).or_default() += 1;
                }
                let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if ordinary_directory(&meta) {
                    let (children, size) = measure(&entry.path(), None);
                    count += children;
                    bytes += size;
                } else if meta.is_file() {
                    bytes += meta.len();
                }
            }
            (count, bytes)
        }
        let mut prefixes = BTreeMap::new();
        let (count, bytes) = measure(&self.path, Some(&mut prefixes));
        json!({ "count": count, "bytes": bytes, "prefixes": prefixes })
    }

    pub(super) fn finish(self, journal: &mut Journal, step: &str, attempt: u32) {
        let record = Self::record_name(step, attempt);
        let saved = journal.read_value(&record);
        let created_seq = saved
            .as_ref()
            .or_else(|| journal.last("check temp created", step, attempt))
            .and_then(|event| event["seq"].as_u64())
            .unwrap_or(0);
        let previous = journal
            .events()
            .iter()
            .rev()
            .take_while(|event| event["seq"].as_u64().unwrap_or(0) > created_seq)
            .find(|event| {
                event["step"] == step
                    && event["attempt"] == attempt
                    && (event["kind"] == "check temp leftovers"
                        || (event["kind"] == "cleanup"
                            && event["action"] == "check temp leftovers"))
            });
        let receipt = |data: &Value| {
            json!({
                "kind": "cleanup", "action": "check temp leftovers",
                "step": step, "attempt": attempt, "tempLeftovers": data
            })
        };
        // If deletion was interrupted, keep the measurement from before it began.
        let mut leftovers = if let Some(previous) = previous {
            previous["tempLeftovers"].clone()
        } else {
            let data = self.leftovers();
            if journal.append(receipt(&data)).is_err() {
                return;
            }
            data
        };
        if let Err(error) = remove_entry(&self.path) {
            leftovers["deletionError"] = json!(error.to_string());
            let _ = journal.append(receipt(&leftovers));
            return;
        }
        let _ = fs::remove_file(Self::owner_path(&self.path));
        let _ = fs::remove_file(journal.file(&record));
    }
}

#[cfg(test)]
mod temp_recovery_tests {
    use super::*;

    #[test]
    fn writer_setup_records_each_command_measurement_after_end() {
        let root = temp_dir("test", "writer-setup-accounting").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let writer = root.join("writer");
        for dir in [&home, &repo, &writer] {
            fs::create_dir_all(dir).unwrap();
        }
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        let mut journal = Journal::create(&home, "setup-accounting", &json!({})).unwrap();
        let mut slot = CheckSlot::acquire_production_in_for(
            &home,
            &mut journal,
            "setup",
            1,
            &[root.join("slot")],
            false,
            Some(std::ffi::OsStr::new("1")),
            &paths,
            None,
            false,
        )
        .unwrap();
        let plan = crate::verify::Plan::from_pin(&json!({
            "setup": ["exit 0", "exit 7", "exit 99"], "setupSource": "args.setup",
            "checks": [], "checkSource": "checks", "verify": [], "verifySource": "args.verify",
            "fullLocal": [], "fullInCi": false, "env": {}, "checkEnvTemplate": {}, "writerEnv": {}
        }), None).unwrap();
        let prepared = slot.prepare_writer_setup(&paths, &plan).unwrap();
        let (evidence, recorded) = slot
            .run_writer_setup_commands(
                &mut journal,
                "setup",
                1,
                &plan,
                &writer,
                &root.join("logs"),
                Duration::from_secs(10),
                &prepared,
            )
            .unwrap();
        assert!(recorded);
        assert_eq!(evidence.len(), 2);
        for index in 1..=2 {
            let start = journal
                .events()
                .iter()
                .find(|row| row["kind"] == "check started" && row["commandIndex"] == index)
                .unwrap();
            let end = journal
                .events()
                .iter()
                .find(|row| row["kind"] == "check ended" && row["commandIndex"] == index)
                .unwrap();
            let measure = journal
                .events()
                .iter()
                .find(|row| {
                    row["kind"] == "accounting"
                        && row["action"] == "command"
                        && row["commandIndex"] == index
                })
                .unwrap();
            assert!(start["seq"].as_u64().unwrap() < end["seq"].as_u64().unwrap());
            assert!(end["seq"].as_u64().unwrap() < measure["seq"].as_u64().unwrap());
            assert!(measure["cpuMs"].is_u64() || measure["cpuMs"] == "unavailable");
        }
        drop(slot);
        remove(&root);
    }

    #[test]
    fn temp_is_ignored_by_git_and_recovered_after_receipt_boundary() {
        let root = temp_dir("test", "round-recovery").unwrap();
        let checkout = root.join("checkout");
        fs::create_dir(&checkout).unwrap();
        Git::new(&checkout)
            .run(&["init", "--quiet", "--template="])
            .unwrap();
        let mut journal = Journal::create(&root, "recovery", &json!({})).unwrap();
        let temp = RoundTemp::for_attempt(&checkout, &mut journal, "checks", 1).unwrap();
        let path = temp.path.clone();
        fs::write(path.join("fixture-one"), b"x").unwrap();
        assert!(Git::new(&checkout)
            .run(&["status", "--porcelain"])
            .unwrap()
            .is_empty());
        drop(temp);
        RoundTemp::reconcile(&checkout, &mut journal, "checks", 1);
        assert!(!path.exists());
        let receipt = journal.last("cleanup", "checks", 1).unwrap();
        assert_eq!(receipt["tempLeftovers"]["count"], 1);
        assert_eq!(receipt["tempLeftovers"]["bytes"], 1);
        remove(&root);
    }

    #[test]
    fn stale_owner_and_reused_process_are_reclaimed() {
        let root = temp_dir("test", "round-owner").unwrap();
        let checkout = root.join("checkout");
        let mut child = Command::new(find_bash())
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let stale = RoundTemp::temp_root(&checkout).join(format!(".zt-{pid}-deadbeef"));
        fs::create_dir_all(stale.parent().unwrap()).unwrap();
        fs::create_dir(&stale).unwrap();
        write_json_atomic(
            &RoundTemp::owner_path(&stale),
            &json!({ "pid": pid, "start": "old" }),
        )
        .unwrap();
        let reused =
            RoundTemp::temp_root(&checkout).join(format!(".zt-{}-deadbeef", std::process::id()));
        fs::create_dir(&reused).unwrap();
        write_json_atomic(
            &RoundTemp::owner_path(&reused),
            &json!({ "pid": std::process::id(), "start": "different-start" }),
        )
        .unwrap();
        let mut journal = Journal::create(&root, "owner", &json!({})).unwrap();
        let current = RoundTemp::for_attempt(&checkout, &mut journal, "checks", 1).unwrap();
        assert!(!stale.exists());
        if process_start(std::process::id()).is_some() {
            assert!(!reused.exists());
        }
        current.finish(&mut journal, "checks", 1);
        remove(&root);
    }

    #[test]
    fn stale_sweep_records_in_original_journal() {
        let root = temp_dir("test", "round-sweep").unwrap();
        let checkout = root.join("checkout");
        fs::create_dir(&checkout).unwrap();
        let mut original = Journal::create(&root, "sweep", &json!({})).unwrap();
        let temp = RoundTemp::for_attempt(&checkout, &mut original, "checks", 1).unwrap();
        let path = temp.path.clone();
        fs::write(path.join("item-one"), b"x").unwrap();
        let owner = json!({ "pid": std::process::id(), "start": "different-start", "journal": original.dir, "step": "checks", "attempt": 1 });
        write_json_atomic(&RoundTemp::owner_path(&path), &owner).unwrap();
        drop(original);
        RoundTemp::sweep(&checkout);
        if process_start(std::process::id()).is_some() {
            assert!(!path.exists());
            let (journal, _) = Journal::open(&root, "sweep").unwrap();
            let events = journal.snapshot().unwrap();
            assert_eq!(journal::latest_temp_leftovers(&events).unwrap()["count"], 1);
        }
        remove(&root);
    }

    #[test]
    fn status_uses_cleanup_record_independently_of_done() {
        let root = temp_dir("test", "round-status").unwrap();
        let mut journal = Journal::create(&root, "status", &json!({})).unwrap();
        journal.append(json!({ "kind": "cleanup", "action": "check temp leftovers", "step": "checks", "attempt": 1, "tempLeftovers": { "count": 1, "bytes": 2, "prefixes": { "item-*": 1 } } })).unwrap();
        journal.append(json!({ "kind": "done", "step": "checks", "attempt": 1, "result": { "evidence": [] } })).unwrap();
        assert_eq!(
            journal.last("done", "checks", 1).unwrap()["result"],
            json!({ "evidence": [] })
        );
        assert_eq!(
            journal::latest_temp_leftovers(journal.events()).unwrap()["count"],
            1
        );
        journal.append(json!({ "kind": "cleanup", "action": "check temp leftovers", "step": "verify", "attempt": 1, "tempLeftovers": { "count": 0, "bytes": 0, "prefixes": {} } })).unwrap();
        assert_eq!(
            journal::latest_temp_leftovers(journal.events()).unwrap()["count"],
            1
        );
        journal.append(json!({ "kind": "cleanup", "action": "check temp leftovers", "step": "verify", "attempt": 1, "tempLeftovers": { "count": 0, "bytes": 0, "prefixes": {}, "deletionError": "blocked" } })).unwrap();
        assert_eq!(
            journal::latest_temp_leftovers(journal.events()).unwrap()["deletionError"],
            "blocked"
        );
        remove(&root);
    }
}
