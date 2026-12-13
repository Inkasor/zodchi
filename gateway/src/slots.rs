//! Cross-process limit on concurrent provider jobs with one locked file per slot.

use crate::{store, Res};
use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
    thread,
    time::Duration,
};

const PAUSE: Duration = Duration::from_millis(100);

/// Stays locked until dropped. Empty when the home sets no limit.
pub type Slot = Option<File>;

/// Waits for a free slot. Returns `None` once the job has a final record.
pub fn wait(home: &Path, job: &Path) -> Res<Option<Slot>> {
    let limit = limit(home)?;
    let slots = home.join("slots");
    if limit > 0 {
        fs::create_dir_all(&slots)
            .map_err(|e| format!("Cannot create {}, {e}", slots.display()))?;
    }
    let done = job.join("final.json");
    loop {
        let slot = if limit == 0 {
            Some(None)
        } else {
            claim(&slots, limit)?.map(Some)
        };
        if exists(&done)? {
            return Ok(None);
        }
        if slot.is_some() {
            return Ok(slot);
        }
        thread::sleep(PAUSE);
    }
}

fn exists(path: &Path) -> Res<bool> {
    path.try_exists()
        .map_err(|e| format!("Cannot inspect {}, {e}", path.display()))
}

fn limit(home: &Path) -> Res<u64> {
    let path = home.join("config.json");
    if !exists(&path)? {
        return Ok(0);
    }
    let config = store::read(&path)?;
    let map = config
        .as_object()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    map.get("maxParallelJobs").map_or(Ok(0), |value| {
        value.as_u64().ok_or_else(|| {
            format!(
                "maxParallelJobs in {} must be a non-negative integer",
                path.display()
            )
        })
    })
}

fn claim(slots: &Path, limit: u64) -> Res<Option<File>> {
    for index in 0..limit {
        let path = slots.join(format!("{index}.lock"));
        let broken = |e: io::Error| format!("Cannot lock {}, {e}", path.display());
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(broken)?;
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(broken(e)),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "zodchi-slots-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn capacity_is_bounded_and_released_on_drop() {
        let slots = scratch("capacity");
        let first = claim(&slots, 2).unwrap();
        let second = claim(&slots, 2).unwrap();
        assert!(first.is_some() && second.is_some());
        assert!(claim(&slots, 2).unwrap().is_none());
        drop(first);
        assert!(claim(&slots, 2).unwrap().is_some());
        drop(second);
        fs::remove_dir_all(slots).unwrap();
    }

    #[test]
    fn config_and_final_record_are_respected() {
        let home = scratch("config");
        let job = home.join("job");
        let config = home.join("config.json");
        assert!(matches!(wait(&home, &job), Ok(Some(None))));
        fs::write(&config, r#"{"maxParallelJobs":0}"#).unwrap();
        assert!(matches!(wait(&home, &job), Ok(Some(None))));
        assert!(!home.join("slots").exists());
        fs::write(&config, r#"{"maxParallelJobs":-1}"#).unwrap();
        assert!(wait(&home, &job).is_err());
        fs::write(&config, r#"{"maxParallelJobs":1}"#).unwrap();
        let held = wait(&home, &job).unwrap();
        assert!(matches!(held, Some(Some(_))));
        fs::create_dir_all(&job).unwrap();
        fs::write(job.join("final.json"), "{}").unwrap();
        assert!(wait(&home, &job).unwrap().is_none());
        drop(held);
        fs::remove_dir_all(home).unwrap();
    }
}
