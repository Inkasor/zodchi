use serde_json::Value;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use super::is_link;

pub(super) const POLL: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(super) struct Transport {
    disconnect: Option<Release>,
    disconnect_active: bool,
    hold_completion: Option<Release>,
    held: Vec<Value>,
}

struct Release {
    marker: PathBuf,
    step: Option<String>,
}

impl Transport {
    // Each app-server process reads its own fixture home's rules at launch.
    pub(super) fn load(home: &Path) -> io::Result<Self> {
        let path = home.join("fake-flow-transport.json");
        if !regular_file(&path)? {
            return Ok(Self::default());
        }
        let config: Value = serde_json::from_slice(&fs::read(path)?)?;
        let cwd = env::current_dir()?;
        let cwd_name = cwd.file_name().unwrap_or_default().to_string_lossy();
        if config["beforeInitializeCwdSuffix"]
            .as_str()
            .is_some_and(|suffix| !suffix.is_empty() && cwd_name.ends_with(suffix))
        {
            return Err(io::Error::other("fixture disconnected before initialize"));
        }
        let disconnect = Release::load(home, &config["disconnectOnRelease"], &cwd_name)?;
        Ok(Self {
            disconnect_active: disconnect.as_ref().is_some_and(|rule| rule.step.is_none()),
            disconnect,
            hold_completion: Release::load(home, &config["holdCompletion"], &cwd_name)?,
            held: Vec::new(),
        })
    }

    pub(super) fn turn_started(&mut self, step: &str) {
        if self
            .disconnect
            .as_ref()
            .and_then(|rule| rule.step.as_deref())
            == Some(step)
        {
            self.disconnect_active = true;
        }
    }

    pub(super) fn completion(&mut self, step: &str, message: Value) -> io::Result<Option<Value>> {
        if let Some(rule) = &self.hold_completion {
            if rule.step.as_deref().is_none_or(|wanted| wanted == step)
                && !regular_file(&rule.marker)?
            {
                self.held.push(message);
                return Ok(None);
            }
        }
        Ok(Some(message))
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.disconnect_active || !self.held.is_empty()
    }

    pub(super) fn poll(&mut self) -> io::Result<Vec<Value>> {
        if self.disconnect_active {
            let rule = self.disconnect.as_ref().expect("active disconnect rule");
            if regular_file(&rule.marker)? {
                return Err(io::Error::other("fixture disconnected on release"));
            }
        }
        if !self.held.is_empty() {
            let rule = self.hold_completion.as_ref().expect("held completion rule");
            if regular_file(&rule.marker)? {
                return Ok(std::mem::take(&mut self.held));
            }
        }
        Ok(Vec::new())
    }
}

impl Release {
    fn load(home: &Path, rule: &Value, cwd_name: &str) -> io::Result<Option<Self>> {
        if rule.is_null() {
            return Ok(None);
        }
        let marker = rule["marker"]
            .as_str()
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
            .ok_or_else(|| io::Error::other("expected a fixture release marker filename"))?;
        let step = rule["step"].as_str().filter(|step| !step.is_empty());
        let suffix = rule["cwdSuffix"]
            .as_str()
            .filter(|suffix| !suffix.is_empty());
        if let Some(suffix) = suffix {
            if !cwd_name.ends_with(suffix) {
                return Ok(None);
            }
        } else if step.is_none() {
            return Err(io::Error::other(
                "expected a fixture cwd suffix or turn step",
            ));
        }
        Ok(Some(Self {
            marker: home.join(marker),
            step: step.map(str::to_owned),
        }))
    }
}

fn regular_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !is_link(&metadata) => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "expected a regular fixture file at {}",
            path.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn check_gate(home: &Path) -> io::Result<()> {
    if !regular_file(&home.join("fake-worker-check-gate"))? {
        return Err(io::Error::other(
            "expected an opted-in worker verification gate",
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let ready = home.join("worker-ready");
    match fs::File::create_new(&ready) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && regular_file(&ready)? => {}
        Err(error) => return Err(error),
    }
    let release = home.join("worker-release");
    while !regular_file(&release)? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "worker fixture was not released",
            ));
        }
        thread::sleep(POLL);
    }
    Ok(())
}
