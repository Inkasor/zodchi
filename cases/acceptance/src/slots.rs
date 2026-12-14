//! Exercise the worker limit across real OS locks and process boundaries.
use crate::lab::{gateway_client::claude, *};
use serde_json::json;
use std::{
    fs::File,
    thread,
    time::{Duration, Instant},
};

fn hold(l: &Lab, index: u8) -> File {
    let path = l.store.join(format!("slots/{index}.lock"));
    put(&path, "");
    let file = File::options().read(true).write(true).open(path).unwrap();
    file.lock().unwrap();
    file
}

fn waiting(l: &Lab, key: &str, release: impl FnOnce()) {
    l.queue(key, &claude());
    let dir = l.job(key);
    let mut command = l.work_cmd(key, false);
    {
        let mut running = l.background(&mut command);
        let deadline = Instant::now() + Duration::from_secs(12);
        let locked = dir.join("worker.lock");
        while !locked.is_file()
            && running.try_wait().unwrap().is_none()
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(Duration::from_millis(320));
        let blocked = locked.is_file()
            && running.try_wait().unwrap().is_none()
            && !dir.join("final.json").exists()
            && json_file(dir.join("job.json"))["status"] == "queued";
        release();
        loop {
            if let Some(status) = running.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                let _ = running.kill();
                let _ = running.wait();
                panic!("worker failed to release");
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(blocked, "worker must not start while every slot is held");
    }
}

pub fn run() {
    scenario(
        "Workers wait for a free slot and release it on exit",
        &[489],
        || {
            let l = Lab::gateway();
            put(l.store.join("config.json"), r#"{"maxParallelJobs":2}"#);
            let first = hold(&l, 0);
            let second = hold(&l, 1);
            waiting(&l, "queued", move || drop(first));
            assert_eq!(
                json_file(l.job("queued").join("final.json"))["status"],
                "succeeded"
            );
            let released = File::options()
                .read(true)
                .write(true)
                .open(l.store.join("slots/0.lock"))
                .unwrap();
            released.try_lock().unwrap();
            drop(second);
            assert!(!l.store.join("slots/2.lock").exists());
        },
    );
    scenario(
        "Worker obeys configuration and respects an intervening final record",
        &[490],
        || {
            let l = Lab::gateway();
            let config = l.store.join("config.json");
            assert_eq!(l.perform("default", &claude())["status"], "succeeded");
            put(&config, r#"{"maxParallelJobs":0}"#);
            assert_eq!(l.perform("none", &claude())["status"], "succeeded");
            assert!(!l.store.join("slots").exists());
            put(&config, r#"{"maxParallelJobs":-1}"#);
            let invalid = l.perform("bad", &claude());
            assert_eq!(invalid["status"], "failed");
            assert!(invalid["error"]
                .as_str()
                .unwrap()
                .contains("maxParallelJobs"));
            let l = Lab::gateway();
            put(l.store.join("config.json"), r#"{"maxParallelJobs":1}"#);
            let held = hold(&l, 0);
            let path = l.job("finished").join("final.json");
            let record = json!({"status":"failed","error":"already closed"});
            waiting(&l, "finished", || put(&path, record.to_string()));
            assert_eq!(json_file(path), record);
            assert!(!l.dir.join("answer.args").exists());
            drop(held);
        },
    );
}
