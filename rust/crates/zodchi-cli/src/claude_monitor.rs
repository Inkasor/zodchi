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

// Scope only a trusted host identity to a new run. Failed host authentication is
// intentionally indistinguishable from an ordinary unowned CLI invocation.
pub(super) fn with_cli_owner<T>(
    home: &Path,
    host: Option<&mut host::HostBinding>,
    start: impl FnOnce() -> T,
) -> T {
    if let Some(host) = host {
        if host.authorize() {
            if let Ok(binding) = crate::claude_channel::provision_original(home, host.session()) {
                if crate::claude_channel::binding::ensure_project(&binding.dir, host.cwd()).is_ok()
                {
                    return zodchi_flow::journal::owner_delivery::with_package_owner(
                        &binding.owner,
                        start,
                    );
                }
            }
        }
    }
    start()
}

pub(super) fn mark_owner_delivery(
    home: &Path,
    host: Option<&mut host::HostBinding>,
    result: &mut serde_json::Value,
) {
    let Some(id) = result.get("runId").and_then(serde_json::Value::as_str) else {
        return;
    };
    let Ok((_, run)) = zodchi_flow::journal::Journal::open(home, id) else {
        return;
    };
    let pin = &run["ownerDelivery"];
    if pin["pinVersion"].as_u64() == Some(1)
        && pin["host"].as_str() == Some("claude-code")
        && pin["conversationId"]
            .as_str()
            .and_then(|id| Owner::new(Host::ClaudeCode, id).ok())
            .is_some()
    {
        let delivered = host.is_some_and(|host| {
            host.authorize() && pin["conversationId"].as_str() == Some(host.session())
        });
        result["ownerDelivery"] = serde_json::json!(if delivered {
            "claude-code"
        } else {
            "other-conversation"
        });
    }
}

pub(super) fn run(args: &[String]) -> Result<u8> {
    if !args.is_empty() {
        return fail("Usage: zodchi claude-monitor");
    }
    let Some(mut host) = host::HostBinding::capture() else {
        return Ok(0);
    };
    let home = std::env::var_os("ZODCHI_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| zodchi_core::config::user_home().join(".zodchi"));
    let mut current: Option<(String, Monitor)> = None;
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    loop {
        if !host.alive() {
            return Ok(0);
        }
        let mut broken = false;
        let result = tick_host(&home, &mut host, &mut current, |line| {
            let result = stdout.write_all(line).and_then(|_| stdout.flush());
            broken = result
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe);
            result
        });
        if broken {
            return Ok(0);
        }
        if let Err(error) = result {
            eprintln!("{error}");
        }
        thread::sleep(Duration::from_secs(1));
    }
}

pub(super) fn tick_host(
    home: &Path,
    host: &mut host::HostBinding,
    current: &mut Option<(String, Monitor)>,
    write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<()> {
    if !host.authorize() {
        return Ok(());
    }
    let session = host.session().to_owned();
    if current.as_ref().is_none_or(|(id, _)| id != &session) {
        let owner = Owner::new(Host::ClaudeCode, &session)?;
        *current = Some((session.clone(), Monitor::new(home, owner)));
    }
    let cwd = host.cwd().to_owned();
    current.as_mut().unwrap().1.tick(
        || {
            host.authorize()
                && host.session() == session
                && authorize_binding(home, &session, &cwd, || true)
        },
        write,
    )
}

fn authorize_binding(home: &Path, session: &str, cwd: &Path, check: impl FnOnce() -> bool) -> bool {
    let dir = home
        .join("claude-channel")
        .join(zodchi_core::util::sha256_hex(session));
    check() && dir.is_dir() && crate::claude_channel::binding::ensure_project(&dir, cwd).is_ok()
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

#[cfg(test)]
mod migration_tests {
    use super::*;
    use serde_json::json;
    use zodchi_flow::journal::{owner_delivery::with_package_owner, Journal};

    #[test]
    fn monitor_authenticates_before_migrating_and_offering() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let session = "legacy-session";
        let owner = Owner::new(Host::ClaudeCode, session).unwrap();
        let dir = home
            .join("claude-channel")
            .join(zodchi_core::util::sha256_hex(session));
        std::fs::create_dir_all(&dir).unwrap();
        with_package_owner(&owner, || {
            let mut journal =
                Journal::create(home, "legacy-run", &json!({"workflow":"code-package"})).unwrap();
            let _lock = journal.lock().unwrap();
            journal.load().unwrap();
            journal
                .append(json!({"kind":"waiting", "question":"Continue?"}))
                .unwrap();
        });
        let mut monitor = Monitor::new(home, owner);
        let mut offered = Vec::new();
        monitor
            .tick(
                || authorize_binding(home, session, home, || false),
                |line| {
                    offered.push(line.to_vec());
                    Ok(())
                },
            )
            .unwrap();
        assert!(!dir.join("project.json").exists());
        assert!(offered.is_empty());
        monitor
            .tick(
                || authorize_binding(home, session, home, || true),
                |line| {
                    offered.push(line.to_vec());
                    Ok(())
                },
            )
            .unwrap();
        assert!(dir.join("project.json").exists());
        assert_eq!(offered.len(), 1);
        let notice: serde_json::Value = serde_json::from_slice(&offered[0]).unwrap();
        assert_eq!(notice["kind"], "question");
    }
}
