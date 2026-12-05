use super::*;

pub(super) fn git_command() -> Command {
    let command = command_without_window("git");
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        if std::env::var_os("ZODCHI_GIT_CONSOLE").as_deref() != Some(std::ffi::OsStr::new("window"))
        {
            // Avoid a console host per Git start; Git starts its own children detached too.
            command.creation_flags(0x0000_0008);
        }
        command
    };
    command
}

/// With `ZODCHI_GIT_TRACE=<file>`, every git start of the engine appends one JSON line: the zodchi process (pid and
/// its first arguments), the git arguments, the time it took and the engine source line that asked. For measuring
/// only; nothing reads the file.
pub(super) fn trace(args: &[&str], started: std::time::Instant, at: &std::panic::Location<'_>) {
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let process: Vec<String> = std::env::args().skip(1).take(3).collect();
    let line = serde_json::json!({
        "pid": std::process::id(), "process": process, "git": args.iter().take(4).collect::<Vec<_>>(),
        "ms": started.elapsed().as_millis() as u64, "at": format!("{}:{}", at.file(), at.line()),
    });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

/// Dispatch records are separate from process starts, including a local hit in the program backend.
pub(super) fn trace_dispatch(operation: &str, selected: Backend, rejection: Option<&str>) {
    if std::env::var("ZODCHI_GIT_TRACE_DISPATCH").as_deref() != Ok("1") {
        return;
    }
    let Some(file) = std::env::var_os("ZODCHI_GIT_TRACE") else {
        return;
    };
    let backend = match selected {
        Backend::Program => "program",
        Backend::Gix => "gix",
        Backend::Both => "both",
    };
    let line = serde_json::json!({
        "pid": std::process::id(), "via": "dispatch", "operation": operation,
        "backend": backend, "fast_hit": rejection.is_none(), "rejection": rejection,
    });
    if let Ok(mut out) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = writeln!(out, "{line}");
    }
}

pub(super) fn compare_backend<T: std::fmt::Debug + PartialEq>(
    operation: &str,
    answer: T,
    program: Result<T>,
) -> Result<T> {
    match program {
        Ok(program) if answer == program => Ok(program),
        Ok(program) => fail(format!(
            "{operation} backend mismatch: program={program:?}, gix={answer:?}"
        )),
        Err(error) => fail(format!(
            "{operation} backend mismatch: program error={error}, gix={answer:?}"
        )),
    }
}

pub(super) fn backend() -> Backend {
    match std::env::var("ZODCHI_GIT_BACKEND").as_deref() {
        Ok("gix") => Backend::Gix,
        Ok("both") => Backend::Both,
        _ => Backend::Program,
    }
}

impl Git {
    /// Use read-only Git settings for the preview's synchronous gates, including commands issued by shared helpers.
    #[doc(hidden)]
    pub fn with_preview<T>(run: impl FnOnce() -> T) -> T {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                PREVIEW.set(self.0);
            }
        }
        let _restore = Restore(PREVIEW.replace(true));
        run()
    }

    pub(super) fn command(&self, env: &[(&str, OsString)]) -> Command {
        let mut c = git_command();
        c.arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"]);
        // Every path the engine passes is a literal file path, never a pattern.
        c.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_LITERAL_PATHSPECS", "1");
        for key in [
            "GIT_INDEX_FILE",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
        ] {
            c.env_remove(key);
        }
        for (k, v) in env {
            c.env(k, v);
        }
        if PREVIEW.get() {
            // Status can otherwise refresh the user's index, and Git can fetch missing objects in partial clones.
            // Use a direct scan instead of starting or calling the repository's filesystem monitor.
            c.env("GIT_OPTIONAL_LOCKS", "0")
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["-c", "core.fsmonitor=false"]);
        }
        c
    }

    /// Runs git and returns its output, whatever the exit code.
    #[track_caller]
    pub fn output(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<Output> {
        let started = std::time::Instant::now();
        let output = self.output_untraced(args, env, stdin);
        trace(args, started, std::panic::Location::caller());
        output
    }

    pub(super) fn output_untraced(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<Output> {
        let mut c = self.command(env);
        c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = c
            .spawn()
            .map_err(|e| GatewayError(format!("git could not start: {e}")))?;
        if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(bytes)?;
        }
        Ok(child.wait_with_output()?)
    }

    /// Runs git and returns its stdout; a non-zero exit is an error that quotes git.
    #[track_caller]
    pub fn run_env(
        &self,
        args: &[&str],
        env: &[(&str, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<String> {
        let out = self.output(args, env, stdin)?;
        if !out.status.success() {
            return fail(format!(
                "git {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Exit 0 is true, 1 is false, anything else an error.
    #[track_caller]
    pub fn test(&self, args: &[&str]) -> Result<bool> {
        let out = self.output(args, &[], None)?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => fail(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }
}
