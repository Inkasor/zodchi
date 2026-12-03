use std::{
    io::{self, Write},
    path::Path,
    thread,
    time::Duration,
};
use zodchi_core::util::{fail, Result};
use zodchi_flow::journal::owner_delivery::{monitor::Cursor, Host, Owner};

pub(crate) mod host;
mod output;

pub(super) fn run(args: &[String]) -> Result<u8> {
    if !args.is_empty() {
        return fail("Usage: zodchi claude-monitor");
    }
    let Some(mut host) = host::HostBinding::capture() else {
        return Ok(0);
    };
    let Ok(owner) = Owner::new(Host::ClaudeCode, host.session()) else {
        return Ok(0);
    };
    let home = std::env::var_os("ZODCHI_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| zodchi_core::config::user_home().join(".zodchi"));
    let mut monitor = Monitor::new(&home, owner);
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    loop {
        if !host.alive() {
            return Ok(0);
        }
        let mut binding_failed = false;
        let mut broken = false;
        let result = monitor.tick(
            || {
                let authorized = host.authorize()
                    && std::fs::read(
                        home.join("claude-channel")
                            .join(zodchi_core::util::sha256_hex(host.session()))
                            .join("project.json"),
                    )
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<std::path::PathBuf>(&bytes).ok())
                    .is_some_and(|project| project.as_path() == host.cwd());
                binding_failed |= !authorized;
                authorized
            },
            |line| {
                let result = stdout.write_all(line).and_then(|_| stdout.flush());
                if result
                    .as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
                {
                    broken = true;
                }
                result
            },
        );
        if broken || binding_failed {
            return Ok(0);
        }
        if let Err(error) = result {
            eprintln!("{error}");
        }
        thread::sleep(Duration::from_secs(1));
    }
}

pub(super) struct Monitor(Cursor);

impl Monitor {
    pub(super) fn new(home: &Path, owner: Owner) -> Self {
        Self(Cursor::new(home, owner))
    }

    pub(super) fn tick(
        &mut self,
        authorize: impl FnMut() -> bool,
        mut write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<()> {
        self.0.tick(authorize, |notice| {
            let line = output::line(notice);
            if line.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Monitor notice is too large",
                ));
            }
            write(&line)
        })
    }
}
