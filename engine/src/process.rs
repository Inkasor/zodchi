use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;

pub(crate) struct RealProcess<'a> {
    pub(crate) cwd: Option<&'a Path>,
    pub(crate) temp: Option<&'a Path>,
}

impl z3::Process for RealProcess<'_> {
    fn start(&self, program: &OsStr, args: &[&OsStr]) -> io::Result<z3::ProcessOutput> {
        let mut command = std::process::Command::new(program);
        command.args(args);
        if let Some(dir) = self.cwd {
            command.current_dir(dir);
        }
        if let Some(dir) = self.temp {
            command.env("TMP", dir).env("TEMP", dir).env("TMPDIR", dir);
        }
        let output = command.output()?;
        Ok(z3::ProcessOutput {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn start_input(
        &self,
        program: &OsStr,
        args: &[&OsStr],
        input: &[u8],
    ) -> io::Result<z3::ProcessOutput> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        if program != "rustfmt" || args != ["--emit", "stdout", "--edition", "2021"] {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let tool = std::env::var_os("Z3_RUSTFMT")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file())
            .ok_or(io::ErrorKind::NotFound)?;
        let mut child = Command::new(tool)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let output = std::thread::scope(|scope| {
            let writer = scope.spawn(move || stdin.write_all(input));
            let output = child.wait_with_output();
            writer
                .join()
                .map_err(|_| io::Error::other("formatter input"))??;
            output
        })?;
        Ok(z3::ProcessOutput {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn gateway(&self) -> Option<OsString> {
        std::env::var_os("Z3_GATEWAY")
    }
}
