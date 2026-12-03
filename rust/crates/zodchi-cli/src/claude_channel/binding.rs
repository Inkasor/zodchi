use crate::claude_monitor::host::HostBinding;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};
use zodchi_flow::journal::owner_delivery::{Host, Owner};

#[derive(Clone)]
pub(crate) struct LiveBinding {
    pub home: PathBuf,
    pub owner: Owner,
    pub dir: PathBuf,
    host: Option<Arc<Mutex<HostBinding>>>,
}

pub(super) fn provision_original(home: &Path, conversation: &str) -> Result<LiveBinding> {
    let owner = Owner::new(Host::ClaudeCode, conversation)?;
    let dir = home.join("claude-channel").join(sha256_hex(conversation));
    fs::create_dir_all(&dir)?;
    Ok(LiveBinding {
        home: home.into(),
        owner,
        dir,
        host: None,
    })
}

impl LiveBinding {
    pub(super) fn from_host(home: &Path) -> Result<Self> {
        let host = HostBinding::capture()
            .ok_or_else(|| GatewayError("Claude host unavailable.".into()))?;
        let mut binding = provision_original(home, host.session())?;
        binding.host = Some(Arc::new(Mutex::new(host)));
        Ok(binding)
    }

    pub(super) fn validate(&self) -> Result<()> {
        let Some(host) = &self.host else {
            return if cfg!(test) {
                Ok(())
            } else {
                fail("Claude conversation is not authenticated.")
            };
        };
        let mut host = host
            .lock()
            .map_err(|_| GatewayError("Claude host unavailable.".into()))?;
        if !host.authorize() {
            return fail("Claude conversation is unavailable or changed.");
        }
        ensure_project(&self.dir, host.cwd())
    }

    pub(super) fn lease(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("connection.lock"))?;
        file.try_lock()
            .map_err(|_| GatewayError("Claude conversation already connected.".into()))?;
        Ok(file)
    }
}

pub(crate) fn ensure_project(dir: &Path, cwd: &Path) -> Result<()> {
    let path = dir.join("project.json");
    let project =
        serde_json::to_vec(cwd).map_err(|_| GatewayError("Invalid launch project.".into()))?;
    if !path.exists() {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&project)?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => {
                #[cfg(unix)]
                File::open(dir)?.sync_all()?;
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.error.into()),
        }
    }
    let stored: PathBuf = serde_json::from_slice(&fs::read(path)?)
        .map_err(|_| GatewayError("Invalid launch project.".into()))?;
    if stored.as_path() != cwd {
        return fail("Claude launch project changed.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migrates_missing_project_and_rejects_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        ensure_project(dir.path(), &project).unwrap();
        ensure_project(dir.path(), &project).unwrap();
        assert!(ensure_project(dir.path(), &dir.path().join("other")).is_err());
    }
}
